//! 运行时只从此处读取已解密的渠道。HTTP 回读只能使用 public_config。

mod source;

use crate::{AppError, Result, crypto};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::Mutex,
};
use uuid::Uuid;

static LOCK: Mutex<()> = Mutex::new(());
const FILE: &str = "model-config.json";

#[derive(Serialize, Deserialize)]
pub struct StoredModelConfig {
    pub revision: i64,
    pub config: Value,
    #[serde(skip)]
    pub health: &'static str,
}

fn invalid() -> AppError {
    AppError::conflict("模型配置损坏或无法解密，请核对原工作区密钥与备份，已停止覆盖")
}

fn persist(dir: &Path, stored: &StoredModelConfig, go_hash: Option<&str>) -> Result<()> {
    let mut envelope = serde_json::to_value(stored).map_err(AppError::internal)?;
    if let Some(hash) = go_hash {
        envelope["goSourceSha256"] = json!(hash);
    }
    let raw = serde_json::to_string(&envelope).map_err(AppError::internal)?;
    let encrypted = crypto::encrypt(dir, &raw).map_err(AppError::internal)?;
    let tmp = dir.join(format!(".{FILE}.{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(AppError::internal)?;
    let result = (move || {
        file.write_all(encrypted.as_bytes())?;
        file.sync_all()?;
        drop(file);
        Ok::<_, std::io::Error>(())
    })()
    .and_then(|_| fs::rename(&tmp, dir.join(FILE)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.map_err(AppError::internal)
}

fn read_locked(dir: &Path) -> Result<(StoredModelConfig, Option<String>)> {
    let Some(source::Source {
        value,
        migrate: legacy,
        go_hash,
    }) = source::read(dir)?
    else {
        return Ok((
            StoredModelConfig {
                revision: 1,
                config: json!({"channels": [], "activeChannelId": "", "activeModelId": ""}),
                health: "default",
            },
            None,
        ));
    };
    let mut stored = if value.get("config").is_some() {
        let mut envelope = value;
        if legacy && envelope.get("revision").is_none() {
            envelope["revision"] = json!(1);
        }
        serde_json::from_value::<StoredModelConfig>(envelope).map_err(|_| invalid())?
    } else if legacy && (value.get("channels").is_some() || value.get("baseUrl").is_some()) {
        StoredModelConfig {
            revision: 1,
            config: value,
            health: "migrated",
        }
    } else {
        return Err(invalid());
    };
    if stored.revision < 1
        || !stored.config.is_object()
        || stored.config.get("channels").is_some_and(|c| !c.is_array())
    {
        return Err(invalid());
    }
    if legacy {
        // 部分旧文件只加密单个密钥。先验证旧密钥可读，再替换整个文件，避免生成错误的新密钥。
        fn decode(dir: &Path, channel: &mut Value) -> Result<()> {
            let fields = channel.as_object_mut().ok_or_else(invalid)?;
            for key in ["apiKey", "secretKey"] {
                if let Some(encrypted) = fields.remove(&format!("{key}Encrypted")) {
                    let secret = encrypted.as_str().ok_or_else(invalid)?;
                    if !secret.is_empty() {
                        fields.insert(
                            key.to_owned(),
                            json!(crypto::decrypt(dir, secret).map_err(|_| invalid())?),
                        );
                    }
                }
            }
            Ok(())
        }
        decode(dir, &mut stored.config)?;
        if stored.config.get("channels").is_none()
            && present(&stored.config["apiKey"])
            && present(&stored.config["baseUrl"])
        {
            // 旧单渠道配置脱敏后，浏览器无法再从明文密钥推断默认渠道。
            let cfg = &stored.config;
            let mut channel = json!({"id":"default","name":"默认渠道","baseUrl":cfg["baseUrl"],
                "apiKey":cfg["apiKey"],"apiFormat":cfg["apiFormat"].as_str().unwrap_or("openai")});
            let mut models = cfg["models"].as_array().cloned().unwrap_or_default();
            for key in [
                "model",
                "textModel",
                "imageModel",
                "videoModel",
                "audioModel",
            ] {
                if present(&cfg[key]) && !models.contains(&cfg[key]) {
                    models.push(cfg[key].clone());
                }
            }
            channel["models"] = Value::Array(models);
            for key in ["headers", "secretKey", "interfaceType", "modelProfiles"] {
                if let Some(value) = cfg.get(key) {
                    channel[key] = value.clone();
                }
            }
            stored.config["channels"] = json!([channel]);
        }
        if let Some(channels) = stored
            .config
            .get_mut("channels")
            .and_then(Value::as_array_mut)
        {
            for channel in channels {
                decode(dir, channel)?;
            }
        }
        persist(dir, &stored, go_hash.as_deref())?;
        stored.health = "migrated";
    } else {
        stored.health = "ready";
    }
    Ok((stored, go_hash))
}

pub fn load(dir: &Path) -> Result<StoredModelConfig> {
    let _guard = LOCK.lock().map_err(|_| invalid())?;
    read_locked(dir).map(|(stored, _)| stored)
}

pub fn credential_key(key: &str) -> bool {
    let name = key.replace(['_', '-'], "").to_ascii_lowercase();
    matches!(
        name.as_str(),
        "apikey"
            | "secretkey"
            | "apikeyencrypted"
            | "secretkeyencrypted"
            | "headers"
            | "headersencrypted"
            | "authorization"
            | "cookie"
            | "password"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "privatekey"
            | "clientsecret"
            | "accesskey"
            | "secretaccesskey"
            | "managedreceipt"
    )
}

pub fn hide(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| !credential_key(key));
            for (key, v) in fields {
                if matches!(key.as_str(), "baseUrl" | "referenceAssetOrigin")
                    && v.as_str().is_some_and(|s| s.contains(['?', '#', '@']))
                {
                    *v = json!("");
                } else {
                    hide(v);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(hide),
        _ => {}
    }
}

fn present(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn mark_saved(channel: &mut Value) {
    channel["hasApiKey"] = json!(present(&channel["apiKey"]));
    channel["hasSecretKey"] = json!(present(&channel["secretKey"]));
    channel["hasHeaders"] = json!(channel["headers"].as_array().is_some_and(|h| !h.is_empty()));
}

pub fn public_config(mut config: Value) -> Value {
    mark_saved(&mut config);
    if let Some(channels) = config.get_mut("channels").and_then(Value::as_array_mut) {
        for ch in channels.iter_mut().filter(|ch| ch.is_object()) {
            mark_saved(ch);
        }
    }
    hide(&mut config);
    config["apiKey"] = json!("");
    if let Some(channels) = config.get_mut("channels").and_then(Value::as_array_mut) {
        for ch in channels.iter_mut().filter(|ch| ch.is_object()) {
            ch["apiKey"] = json!("");
            ch["secretKey"] = json!("");
            ch["headers"] = json!([]);
        }
    }
    config
}

fn merge_credentials(next: &mut Map<String, Value>, old: Option<&Value>) -> Result<()> {
    for key in ["baseUrl", "referenceAssetOrigin"] {
        if next
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains(['?', '#', '@']))
        {
            return Err(AppError::bad_request(
                "模型服务地址不能包含凭据、查询参数或片段",
            ));
        }
    }
    let normalized = |key: &str, v: Option<&Value>| {
        v.and_then(Value::as_str)
            .unwrap_or(if key == "apiFormat" { "openai" } else { "" })
            .trim()
            .trim_end_matches('/')
            .to_owned()
    };
    let matching = old.filter(|stored| {
        [
            "baseUrl",
            "apiFormat",
            "referenceAssetOrigin",
            "interfaceType",
        ]
        .iter()
        .all(|key| normalized(key, stored.get(key)) == normalized(key, next.get(*key)))
    });
    for (key, flag) in [
        ("apiKey", "hasApiKey"),
        ("secretKey", "hasSecretKey"),
        ("headers", "hasHeaders"),
    ] {
        next.remove(&format!("{key}Encrypted"));
        let reported = next.remove(flag).and_then(|v| v.as_bool()).unwrap_or(false);
        let empty = match next.get(key) {
            Some(Value::Array(items)) if key == "headers" => items.is_empty(),
            Some(Value::String(s)) if key != "headers" => s.trim().is_empty(),
            None | Some(Value::Null) => true,
            _ => return Err(AppError::bad_request("模型渠道凭据格式无效")),
        };
        if empty {
            if let Some(previous) = matching.and_then(|v| v.get(key)) {
                next.insert(key.to_owned(), previous.clone());
            } else if reported && old.is_some() {
                return Err(AppError::bad_request(
                    "模型渠道连接已变更，请重新填写该渠道凭据",
                ));
            }
        }
    }
    Ok(())
}

pub fn save(dir: &Path, mut config: Value, expected: i64) -> Result<i64> {
    let _guard = LOCK.lock().map_err(|_| invalid())?;
    let (current, go_hash) = read_locked(dir)?;
    if expected != current.revision {
        return Err(AppError::conflict("模型配置版本已更新，请刷新后重试"));
    }
    let fields = config
        .as_object_mut()
        .ok_or_else(|| AppError::bad_request("模型配置格式无效"))?;
    merge_credentials(fields, Some(&current.config))?;
    if let Some(channels) = fields.get_mut("channels") {
        let channels = channels
            .as_array_mut()
            .ok_or_else(|| AppError::bad_request("渠道列表格式无效"))?;
        let mut ids = HashSet::new();
        for channel in channels {
            let id = channel
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| AppError::bad_request("模型渠道缺少 ID"))?
                .to_owned();
            if !ids.insert(id.clone()) {
                return Err(AppError::bad_request("模型渠道 ID 重复"));
            }
            let old = current.config["channels"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["id"].as_str() == Some(&id)));
            merge_credentials(channel.as_object_mut().ok_or_else(invalid)?, old)?;
        }
    }
    let revision = expected.checked_add(1).ok_or_else(invalid)?;
    persist(
        dir,
        &StoredModelConfig {
            revision,
            config,
            health: "ready",
        },
        go_hash.as_deref(),
    )?;
    Ok(revision)
}
