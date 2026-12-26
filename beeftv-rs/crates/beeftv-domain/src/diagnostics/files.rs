use super::{
    probes::ordinary,
    redaction::{Mask, reason, version},
};
use beeftv_core::model_config;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path},
};

fn io(err: std::io::Error) -> &'static str {
    if err.kind() == std::io::ErrorKind::NotFound {
        "missing"
    } else {
        "unreadable"
    }
}

/// 所有路径都从已知工作区根向下逐段检查。拒绝符号链接、重解析点和 Windows 备用数据流。
pub(super) fn file_info(root: &Path, key: &str) -> Result<fs::Metadata, &'static str> {
    let mut cursor = root.to_owned();
    if key.is_empty()
        || key.contains(['\\', ':', '\0'])
        || key.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err("invalid_key");
    }
    let mut meta = fs::symlink_metadata(root).map_err(io)?;
    for part in Path::new(key).components() {
        if !ordinary(&meta) || !meta.is_dir() {
            return Err("invalid_key");
        }
        let Component::Normal(part) = part else {
            return Err("invalid_key");
        };
        cursor.push(part);
        meta = fs::symlink_metadata(&cursor).map_err(io)?;
    }
    if !ordinary(&meta) {
        return Err("invalid_key");
    }
    if !meta.is_file() {
        return Err("not_regular");
    }
    Ok(meta)
}

pub(super) fn config_file(root: &Path, name: &str) -> Result<bool, ()> {
    match file_info(root, name) {
        Ok(meta) if meta.len() <= 16 * 1024 * 1024 => Ok(true),
        Err("missing") => Ok(false),
        _ => Err(()),
    }
}

pub(super) fn model_summary(root: &Path, mask: &Mask) -> Result<Option<Value>, ()> {
    if root == Path::new(":memory:") {
        return Ok(None);
    }
    let rust = config_file(root, "model-config.json")?;
    let go = config_file(root, "local-model-config.json")?;
    if !rust && !go {
        return Ok(None);
    }
    config_file(root, ".settings-key")?;
    let stored = model_config::load(root).map_err(|_| ())?;
    let channels = stored.config["channels"].as_array().ok_or(())?;
    let list: Vec<_> = channels
        .iter()
        .take(100)
        .map(|channel| {
            let count = |key: &str| channel[key].as_array().map_or(0, Vec::len);
            let mut item = json!({"enabled":channel["enabled"].as_bool().unwrap_or(true),
            "modelCount":count("models"),"profileCount":count("modelProfiles")});
            for key in ["id", "apiFormat", "interfaceType"] {
                if let Some(v) = channel[key].as_str() {
                    item[key] = json!(mask.id(v));
                }
            }
            item
        })
        .collect();
    Ok(Some(
        json!({"revision":stored.revision,"channelCount":channels.len(),"channels":list,
        "truncated":channels.len()>100}),
    ))
}

pub(super) fn resource(root: &Path, row: &mut Value, now: DateTime<Utc>) -> bool {
    let key = row["objectKey"].take();
    let status = match row["storage"].as_str() {
        Some("remote") => "not_checked",
        Some("local") if root == Path::new(":memory:") => "unavailable",
        Some("local") => {
            match file_info(root, &format!("resources/{}", key.as_str().unwrap_or(""))) {
                Ok(info) => {
                    row["fileSize"] = json!(info.len());
                    "present"
                }
                Err(status) => status,
            }
        }
        _ => "metadata_missing",
    };
    row["fileStatus"] = json!(status);
    row["sampledAt"] = json!(now);
    !matches!(status, "unavailable" | "unreadable" | "invalid_key")
}

#[derive(Default)]
pub(super) struct Updates {
    pub status: &'static str,
    pub lines: usize,
    pub truncated: bool,
    pub text: String,
}

impl Updates {
    pub fn metadata(&self) -> Value {
        json!({"status":self.status,"lines":self.lines,"truncated":self.truncated})
    }
}

fn update_message(raw: &str) -> Option<String> {
    for event in [
        "update phase=downloading",
        "update phase=verifying",
        "update phase=extracting",
        "update phase=preparing",
        "update phase=restarting",
        "download complete",
        "download start",
        "install preparation elapsed",
        "install prepared version",
        "download resumed file failed verification",
    ] {
        if raw.starts_with(event) {
            return Some(event.to_owned());
        }
    }
    for event in [
        "check failed",
        "download failed",
        "install preparation failed",
        "install quit failed",
        "install helper stopped",
        "install failure",
    ] {
        if raw.starts_with(event) {
            return Some(format!("{event}: {}", reason(raw)));
        }
    }
    None
}

pub(super) fn updates(root: &Path, from: DateTime<Utc>, to: DateTime<Utc>) -> Updates {
    let mut report = Updates {
        status: "missing",
        ..Default::default()
    };
    if root == Path::new(":memory:") {
        return report;
    }
    const MAX: u64 = 256 * 1024;
    for name in ["update.log.1", "update.log"] {
        let meta = match file_info(root, name) {
            Ok(m) => m,
            Err("missing") => continue,
            Err(_) => {
                report.status = "unreadable";
                continue;
            }
        };
        let offset = meta.len().saturating_sub(MAX);
        let mut bytes = Vec::new();
        if fs::File::open(root.join(name))
            .and_then(|mut f| {
                f.seek(SeekFrom::Start(offset))?;
                f.take(MAX).read_to_end(&mut bytes)
            })
            .is_err()
        {
            report.status = "unreadable";
            continue;
        }
        if report.status != "unreadable" {
            report.status = "available";
        }
        report.truncated |= offset > 0;
        for line in String::from_utf8_lossy(&bytes)
            .lines()
            .skip(usize::from(offset > 0))
        {
            let mut parts = line.splitn(3, ' ');
            let Some(at) = parts
                .next()
                .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            else {
                continue;
            };
            if at < from || at > to {
                continue;
            }
            let Some(v) = parts.next().and_then(version) else {
                continue;
            };
            let Some(message) = parts.next().and_then(update_message) else {
                continue;
            };
            report.text.push_str(&format!(
                "{} {v} {message}\n",
                at.with_timezone(&Utc).to_rfc3339()
            ));
            report.lines += 1;
        }
    }
    report
}
