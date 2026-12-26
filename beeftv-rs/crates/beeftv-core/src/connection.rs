//! 官方算力连接只接受固定服务源，授权信息和目录作为一个加密快照原子发布。
//! 不能通过普通渠道配置覆盖来源、密钥或官方公示价格。

use crate::{AppError, Result, crypto, password::sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::Mutex,
};
use uuid::Uuid;

const FILE: &str = "beeftv-connection.json";

pub fn system_dir(root: &Path) -> std::path::PathBuf {
    root.join("personal-workspaces").join("system-models")
}
pub const PRODUCTION: &str = "https://beeftv.app";
static WRITES: Mutex<()> = Mutex::new(());

pub fn origin() -> Result<String> {
    let raw = std::env::var("BEEFTV_ENTERPRISE_TEST_ORIGIN").or_else(|err| match err {
        std::env::VarError::NotPresent => Ok(String::new()),
        _ => Err(AppError::bad_request("测试算力源无效")),
    })?;
    let value = raw.trim().trim_end_matches('/');
    if value.is_empty() || value == PRODUCTION {
        return Ok(PRODUCTION.to_owned());
    }
    let bad = || AppError::bad_request("测试算力源只允许本机回环地址");
    let host = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .ok_or_else(bad)?;
    let loopback = host
        .parse::<SocketAddr>()
        .is_ok_and(|s| s.ip().is_loopback())
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() && ip.is_ipv4())
        || host == "[::1]"
        || ["localhost", "enterprise.localhost"].iter().any(|name| {
            host == *name
                || host
                    .strip_prefix(name)
                    .and_then(|s| s.strip_prefix(':'))
                    .is_some_and(|port| port.parse::<u16>().is_ok())
        });
    if !loopback {
        return Err(bad());
    }
    Ok(value.to_owned())
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Device {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub interval_seconds: u64,
    pub expires_at: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Snapshot {
    pub schema_version: u32,
    pub revision: u64,
    pub status: String,
    pub authorization_origin: String,
    pub provider_base_url: String,
    pub encrypted_api_key: String,
    pub account: Value,
    pub market: String,
    pub group: String,
    pub key_name: String,
    pub token_id: String,
    pub acked: bool,
    pub device: Option<Device>,
    pub connected_at: String,
    pub balance: String,
    pub balance_cny: String,
    pub catalog: Option<Value>,
}

pub struct Credential {
    pub base_url: String,
    pub api_key: String,
    pub account_id: String,
    pub token_id: String,
}

impl Credential {
    pub fn fingerprints(&self) -> (String, String) {
        let snapshot = json!([self.base_url, self.account_id, self.token_id, self.api_key]);
        (
            sha256_hex(&snapshot.to_string()),
            sha256_hex(&format!("{}/v1/audio/transcriptions", self.base_url)),
        )
    }
}

fn invalid() -> AppError {
    AppError::conflict("官方算力连接损坏或无法解密，请检查原工作区密钥")
}

pub fn identity(value: &Value) -> Option<String> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.to_string())
}

impl Snapshot {
    pub fn empty(status: &str) -> Self {
        Self {
            schema_version: 1,
            status: status.into(),
            balance: "unknown".into(),
            ..Self::default()
        }
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let raw = match fs::read_to_string(dir.join(FILE)) {
            Ok(raw) => raw,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::empty("disconnected")),
            Err(e) => return Err(AppError::internal(e)),
        };
        let sealed = raw.starts_with(crypto::PREFIX);
        let clear = if sealed {
            crypto::decrypt(dir, &raw).map_err(|_| invalid())?
        } else {
            raw
        };
        let mut state: Self = serde_json::from_str(&clear).map_err(|_| invalid())?;
        if state.schema_version != 1
            || (!state.encrypted_api_key.is_empty()
                && !state.encrypted_api_key.starts_with(crypto::PREFIX))
        {
            return Err(invalid());
        }
        if !sealed {
            // 旧 Go v1 文件只含已加密凭据，不能信任额外注入的报价或未确认设备令牌。
            state.catalog = None;
            if state.acked
                && !state.encrypted_api_key.is_empty()
                && matches!(
                    state.status.as_str(),
                    "pending" | "connecting" | "connected"
                )
            {
                state.status = "catalog_failed".into();
                state.device = None;
            }
            if !state.acked && state.device.is_some() {
                let mut expired = Self::empty("expired");
                expired.revision = state.revision;
                return Ok(expired);
            }
        }
        Ok(state)
    }

    pub fn credential(&self, dir: &Path) -> Result<Credential> {
        if !self.acked
            || !matches!(
                self.status.as_str(),
                "connected" | "catalog_failed" | "connecting"
            )
        {
            return Err(AppError::conflict("请先完成官方算力连接"));
        }
        let base_url = origin()?;
        if self.market != "enterprise"
            || self.group != "enterprise"
            || self.authorization_origin != base_url
            || self.provider_base_url != base_url
        {
            return Err(AppError::conflict("算力连接与当前服务来源不匹配"));
        }
        let api_key = crypto::decrypt(dir, &self.encrypted_api_key).map_err(|_| invalid())?;
        if api_key.trim().is_empty() || api_key.chars().any(char::is_control) {
            return Err(invalid());
        }
        Ok(Credential {
            account_id: identity(&self.account["id"]).ok_or_else(invalid)?,
            token_id: identity(&Value::String(self.token_id.clone())).ok_or_else(invalid)?,
            base_url,
            api_key,
        })
    }

    // 慢网络请求可在锁外进行，返回结果只能替换其发出时所见的连接。
    pub fn store(&mut self, dir: &Path, expected: u64) -> Result<()> {
        let _lock = WRITES.lock().map_err(|_| invalid())?;
        if Self::load(dir)?.revision != expected {
            return Err(AppError::conflict("官方算力连接已改变，请重新读取"));
        }
        self.schema_version = 1;
        self.revision = expected.checked_add(1).ok_or_else(invalid)?;
        fs::create_dir_all(dir).map_err(AppError::internal)?;
        let clear = serde_json::to_string(&self).map_err(AppError::internal)?;
        let encrypted = crypto::encrypt(dir, &clear).map_err(|_| invalid())?;
        let tmp = dir.join(format!(".{FILE}.{}.tmp", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(AppError::internal)?;
        let updated = (move || {
            file.write_all(encrypted.as_bytes())?;
            file.sync_all()?;
            drop(file);
            Ok::<(), std::io::Error>(())
        })()
        .and_then(|_| fs::rename(&tmp, dir.join(FILE)));
        if updated.is_err() {
            let _ = fs::remove_file(tmp);
        }
        updated.map_err(AppError::internal)
    }
}

pub fn resolve(dir: &Path) -> Result<Credential> {
    let state = Snapshot::load(dir)?;
    if state.status == "connecting" {
        return Err(AppError::conflict("官方算力目录尚未同步"));
    }
    state.credential(dir)
}

/// Only use the catalog issued to the active account and API origin.
pub fn authorized_catalog(dir:&Path)->Result<Option<(Credential,Value)>>{
    let snapshot=Snapshot::load(dir)?;
    if snapshot.status!="connected"|| !snapshot.acked {return Ok(None)}
    let key=snapshot.credential(dir)?;
    let (connection,target)=key.fingerprints();
    Ok(snapshot.catalog.filter(|v|v["connectionFingerprint"]==connection &&
        v["targetFingerprint"]==target && v["models"].is_array()).map(|v|(key,v)))
}
