//! Go 文件和 Rust 文件分开保存，避免两套服务相互覆盖。
use super::{FILE, invalid};
use crate::{AppError, Result, crypto, password};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, path::Path};

const GO_FILE: &str = "local-model-config.json";

fn read_file(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => fs::read_to_string(path).map(Some).map_err(|_| invalid()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(invalid()),
    }
}

fn from_go(dir: &Path, raw: &str) -> Result<Value> {
    let mut doc: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    if doc["schemaVersion"] == 2 {
        let secret = doc["encryptedConfig"]
            .as_str()
            .filter(|s| s.starts_with(crypto::PREFIX))
            .ok_or_else(invalid)?;
        let clear = crypto::decrypt(dir, secret).map_err(|_| invalid())?;
        doc = serde_json::from_str(&clear).map_err(|_| invalid())?;
    }
    if !doc.is_object() || doc.get("encryptedConfig").is_some() {
        return Err(invalid());
    }
    if doc.get("schemaVersion").is_none() {
        if doc.get("config").is_some() || doc.get("revision").is_some() {
            return Err(invalid());
        }
        return Ok(json!({"revision":1,"config":doc}));
    }
    if doc["schemaVersion"] != 1 || !doc["config"].is_object() {
        return Err(invalid());
    }
    // Rust 的保存接口以 1 为起点。Go 已经提交的正版本号逐一保留。
    let rev = doc["revision"]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(invalid)?;
    Ok(json!({"revision":rev.max(1),"config":doc["config"].take()}))
}

pub(super) struct Source {
    pub value: Value,
    pub migrate: bool,
    pub go_hash: Option<String>,
}

pub(super) fn read(dir: &Path) -> Result<Option<Source>> {
    let go = read_file(&dir.join(GO_FILE))?;
    let hash = go.as_deref().map(password::sha256_hex);
    if let Some(raw) = read_file(&dir.join(FILE))? {
        let migrate = !raw.starts_with(crypto::PREFIX);
        let clear = if migrate {
            raw
        } else {
            crypto::decrypt(dir, &raw).map_err(|_| invalid())?
        };
        let value: Value = serde_json::from_str(&clear).map_err(|_| invalid())?;
        let saved = if migrate {
            None
        } else {
            value
                .get("goSourceSha256")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        if hash.is_some() && saved != hash {
            return Err(AppError::conflict(
                "Go 与 Rust 模型配置分别存在或迁入后源文件已变更，请先确认来源，已停止写入",
            ));
        }
        return Ok(Some(Source {
            value,
            migrate,
            go_hash: saved,
        }));
    }
    if let Some(raw) = go {
        return Ok(Some(Source {
            value: from_go(dir, &raw)?,
            migrate: true,
            go_hash: hash,
        }));
    }
    match fs::symlink_metadata(dir.join("local-model-config.json.bak")) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(AppError::conflict(
            "仅检测到 Go 模型配置备份，请先核验并恢复原文件",
        )),
    }
}
