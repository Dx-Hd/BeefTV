//! 每次只在当前个人工作区内装载机密，用于本地比对。不实现 Debug、序列化或跨用户缓存。
mod stream;

use super::*;
use beeftv_core::{connection, crypto, model_config};
use beeftv_db::{Database, repo};
use std::{fs, io::ErrorKind, path::Path};

const HIDDEN: &str = "[已隐藏]";

#[derive(Clone)]
pub struct Policy {
    values: Arc<Vec<String>>,
}

fn invalid() -> AppError {
    AppError::conflict("当前工作区的凭据保护不可用，未发送内容")
}

fn secret_field(key: &str) -> bool {
    model_config::credential_key(key)
        || matches!(
            key.replace(['_', '-'], "").to_ascii_lowercase().as_str(),
            "accesskeyid"
                | "secret"
                | "privatekey"
                | "password"
                | "passphrase"
                | "proxyauthorization"
                | "setcookie"
                | "sessiontoken"
                | "usertoken"
                | "agentownertoken"
                | "ownertoken"
                | "apikeyvalue"
                | "authkey"
                | "xapikey"
                | "xgoogapikey"
                | "xattempttoken"
                | "devicecode"
                | "usercode"
                | "signedurl"
                | "signedheaders"
                | "rawrequest"
                | "rawresponse"
                | "localpath"
                | "filepath"
        )
}

#[derive(Default)]
struct Inventory(Vec<String>);
impl Inventory {
    fn add(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() && !self.0.iter().any(|v| v == text) {
            self.0.push(text.to_owned());
        }
    }

    fn encrypted(&mut self, dir: &Path, text: &str) -> Result<()> {
        if text.starts_with(crypto::PREFIX) {
            self.add(&crypto::decrypt(dir, text).map_err(|_| invalid())?);
        } else {
            self.add(text)
        }
        Ok(())
    }

    fn header(&mut self, value: &str) {
        self.add(value);
        if let Some((_, token)) = value.split_once(' ') {
            self.add(token)
        }
        for field in value.split(';') {
            if let Some((_, v)) = field.split_once('=') {
                self.add(v);
            }
        }
    }

    fn headers(&mut self, value: &Value) {
        match value {
            Value::Array(values) => {
                for header in values {
                    self.headers(header)
                }
            }
            Value::Object(fields) => {
                if let Some(v) = fields.get("value").and_then(Value::as_str) {
                    self.header(v)
                } else {
                    for (k, v) in fields {
                        if !matches!(k.as_str(), "pluginId" | "key" | "name") {
                            self.headers(v)
                        }
                    }
                }
            }
            Value::String(text) => self.header(text),
            _ => {}
        }
    }

    fn config(&mut self, dir: &Path, value: &Value) -> Result<()> {
        match value {
            Value::Object(fields) => {
                for (key, v) in fields {
                    if key.eq_ignore_ascii_case("headers")
                        || key.eq_ignore_ascii_case("extraHeaders")
                    {
                        self.headers(v);
                    } else if key.eq_ignore_ascii_case("headersEncrypted") {
                        if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                            let raw = crypto::decrypt(dir, s).map_err(|_| invalid())?;
                            self.headers(&serde_json::from_str(&raw).map_err(|_| invalid())?);
                        }
                    } else if secret_field(key) {
                        if let Some(s) = v.as_str() {
                            self.encrypted(dir, s)?
                        }
                    } else if v.is_object() || v.is_array() {
                        self.config(dir, v)?;
                    }
                }
            }
            Value::Array(items) => {
                for v in items {
                    self.config(dir, v)?
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn read(dir: &Path) -> Result<Self> {
        let mut values = Self::default();
        let stored = model_config::load(dir).map_err(|_| invalid())?;
        values.config(dir, &stored.config)?;
        let account = connection::Snapshot::load(dir).map_err(|_| invalid())?;
        values.encrypted(dir, &account.encrypted_api_key)?;
        if let Some(device) = account.device {
            values.add(&device.device_code);
            values.add(&device.user_code);
        }
        let storage = beeftv_media::r2::load_config(dir).map_err(|_| invalid())?;
        values.add(&storage.secret_access_key);
        values.add(&storage.access_key_id);
        let token = dir.join("agent_owner_token");
        match fs::symlink_metadata(&token) {
            Ok(info) if info.is_file() && info.len() <= 8192 => {
                values.add(&fs::read_to_string(token).map_err(|_| invalid())?);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            _ => return Err(invalid()),
        }
        Ok(values)
    }

    fn finish(mut self) -> Policy {
        self.0.sort_unstable_by_key(|v| std::cmp::Reverse(v.len()));
        Policy {
            values: Arc::new(self.0),
        }
    }
}

fn matches_value(text: &str, s: &str) -> bool {
    if s.len() >= 5 {
        return text.contains(s);
    }
    // 极短的开发凭据只按完整词比对，避免一个字母让所有普通英文失效。
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
        .any(|word| word == s)
        || text == s
}

impl Policy {
    pub fn load(dir: &Path) -> Result<Self> {
        Ok(Inventory::read(dir)?.finish())
    }

    pub async fn for_workspace(db: &Database, user: &str) -> Result<Self> {
        if user.trim().is_empty() {
            return Err(invalid());
        }
        let dir = db.data_dir();
        let mut values = Inventory::read(dir)?;
        for channel in repo::list_provider_settings(db.pool(), user)
            .await
            .map_err(|_| invalid())?
        {
            values.encrypted(dir, &channel.api_key_encrypted)?;
            values.encrypted(dir, &channel.secret_key_encrypted)?;
            if !channel.extra_json.trim().is_empty() {
                let headers =
                    serde_json::from_str::<Value>(&channel.extra_json).map_err(|_| invalid())?;
                values.headers(&headers);
            }
        }
        Ok(values.finish())
    }

    fn has_secret(&self, text: &str) -> bool {
        self.values.iter().any(|s| matches_value(text, s))
    }
    fn nested(&self, text: &str, depth: usize) -> Option<Value> {
        let text = text.trim();
        if !text.starts_with(['{', '[']) || depth >= 4 || text.len() > 2 << 20 {
            return None;
        }
        let doc = serde_json::from_str::<Value>(text).ok()?;
        let clean = self.clean(&doc, depth + 1);
        (clean != doc).then_some(clean)
    }

    pub fn checked(&self, text: &str) -> Result<()> {
        if self.has_secret(text) || self.nested(text, 0).is_some() {
            return Err(AppError::bad_request(
                "内容含受保护的工作区信息，请移除后重试",
            ));
        }
        validate_message(text)
    }

    fn clean(&self, value: &Value, depth: usize) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (k, v) in map {
                    if !secret_field(k) && !self.has_secret(k) && validate_message(k).is_ok() {
                        out.insert(k.clone(), self.clean(v, depth));
                    }
                }
                Value::Object(out)
            }
            Value::Array(arr) => Value::Array(arr.iter().map(|v| self.clean(v, depth)).collect()),
            Value::String(text) => {
                if let Some(v) = self.nested(text, depth) {
                    return Value::String(v.to_string());
                }
                if self.has_secret(text) || validate_message(text).is_err() {
                    Value::String(HIDDEN.into())
                } else {
                    value.clone()
                }
            }
            _ => value.clone(),
        }
    }

    pub fn cleaned(&self, value: &Value) -> Value {
        self.clean(value, 0)
    }
}
