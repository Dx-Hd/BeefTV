//! 设备授权循环。设备码只在固定源使用，先密封授权再确认，已取消的轮询不能写回。
use super::{call, catalog, successful, unavailable};
use beeftv_core::{
    AppError, Result,
    connection::{self, Device, Snapshot},
    crypto,
    password::sha256_hex,
};
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use url::Url;

const CLIENT: &str = "beeftv-enterprise-v1";
static POLLING: LazyLock<Mutex<HashSet<(PathBuf, String)>>> = LazyLock::new(Mutex::default);

pub(super) fn verify_uri(origin: &str, uri: &str, device_code: &str) -> Result<()> {
    let u = Url::parse(uri).map_err(|_| unavailable())?;
    let root = Url::parse(origin).map_err(|_| unavailable())?;
    if u.origin() != root.origin()
        || !u.username().is_empty()
        || u.password().is_some()
        || !(u.path() == "/desktop-auth" || u.path().starts_with("/desktop-auth/"))
        || u.fragment().is_some()
        || uri.contains(device_code)
        || u.query_pairs().any(|(k, v)| {
            beeftv_core::model_config::credential_key(&k)
                || k.replace(['_', '-'], "").eq_ignore_ascii_case("devicecode")
                || v.contains(device_code)
        })
    {
        return Err(AppError::bad_request("算力授权确认地址无效"));
    }
    Ok(())
}

pub(super) fn account(raw: &Value) -> Result<Value> {
    let id = connection::identity(&raw["id"]).ok_or_else(unavailable)?;
    let mut account = json!({"id":id});
    for name in ["username", "display_name", "email"] {
        if let Some(value) = raw[name]
            .as_str()
            .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control) && !s.contains("://"))
        {
            account[name] = json!(value);
        }
    }
    Ok(account)
}

pub(super) fn balance(state: &mut Snapshot, raw: &Value) -> bool {
    let quota = raw["quota"].as_i64();
    let cny = raw["balance_cny"].as_str().map(str::trim).filter(|s| {
        let (whole, decimal) = s.split_once('.').unwrap_or((s, "00"));
        !whole.is_empty()
            && s.len() <= 32
            && whole.bytes().all(|c| c.is_ascii_digit())
            && decimal.len() == 2
            && decimal.bytes().all(|c| c.is_ascii_digit())
    });
    if quota.is_none() && cny.is_none() {
        return false;
    }
    if quota.map_or_else(
        || cny.is_some_and(|s| s.parse::<f64>() == Ok(0.0)),
        |q| q <= 0,
    ) {
        state.balance = "zero".into();
        state.balance_cny = "0.00".into();
    } else {
        state.balance = "available".into();
        if let Some(amount) = cny {
            state.balance_cny = amount.into();
        }
    }
    true
}

pub(super) async fn request(dir: &Path, expected: u64) -> Result<Snapshot> {
    let root = connection::origin()?;
    let input = json!({"client_id":CLIENT,"scope":"inference","client_version":env!("CARGO_PKG_VERSION"),"hostname":"BeefTV"});
    let (status, data) = call(
        &root,
        Method::POST,
        "/api/oauth/device/code",
        None,
        Some(input),
    )
    .await?;
    if status == 429 {
        return Err(AppError::new(429, "连接尝试过于频繁，请稍后重试"));
    }
    if status != 200 || !successful(&data) {
        return Err(unavailable());
    }
    let text = |field: &str| data[field].as_str().unwrap_or("").trim().to_owned();
    let code = text("device_code");
    let user_code = text("user_code");
    if code.is_empty()
        || user_code.is_empty()
        || user_code.len() > 128
        || user_code.contains(&code)
        || user_code.contains("://")
        || user_code.chars().any(char::is_control)
    {
        return Err(unavailable());
    }
    let mut verification = text("verification_uri");
    if verification.is_empty() {
        verification = format!("{root}/desktop-auth");
    }
    let link = text("verification_uri_complete");
    verify_uri(&root, &verification, &code)?;
    if !link.is_empty() {
        verify_uri(&root, &link, &code)?;
    }
    let seconds = data["expires_in"]
        .as_i64()
        .filter(|n| *n > 0)
        .unwrap_or(900)
        .min(86400);
    let mut state = Snapshot::empty("pending");
    state.authorization_origin = root;
    state.device = Some(Device {
        device_code: code,
        user_code,
        verification_uri: verification,
        verification_uri_complete: link,
        interval_seconds: data["interval"]
            .as_u64()
            .filter(|n| *n != 0)
            .unwrap_or(5)
            .min(3600),
        expires_at: (Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339(),
    });
    state.store(dir, expected)?;
    Ok(state)
}

fn message(code: &str) -> Value {
    json!({"client_id":CLIENT,"device_code":code})
}

pub(super) async fn cancel_remote(state: &Snapshot) -> Result<()> {
    if let Some(device) = &state.device {
        let status = call(
            &state.authorization_origin,
            Method::POST,
            "/api/oauth/device/cancel",
            None,
            Some(message(&device.device_code)),
        )
        .await;
        if !matches!(status, Ok((200 | 204, _))) {
            return Err(AppError::conflict("已停止本地授权，远端取消结果未确认"));
        }
    }
    Ok(())
}

pub(super) fn valid_pending(state: &Snapshot) -> bool {
    state.device.as_ref().is_some_and(|d| {
        DateTime::parse_from_rfc3339(&d.expires_at).is_ok_and(|at| at > Utc::now())
    })
}

pub(super) fn resume(dir: &Path, state: &Snapshot) -> Result<()> {
    if state.authorization_origin != connection::origin()? {
        return Err(unavailable());
    }
    let syncing = state.status == "connecting" && state.acked;
    let tag = if syncing {
        format!("catalog-{}", state.revision)
    } else {
        let code = &state.device.as_ref().ok_or_else(unavailable)?.device_code;
        if code.is_empty() {
            return Err(unavailable());
        }
        sha256_hex(code)
    };
    let key = (dir.to_path_buf(), tag);
    if POLLING
        .lock()
        .map_err(|_| unavailable())?
        .insert(key.clone())
    {
        let mut state = state.clone();
        tokio::spawn(async move {
            if syncing {
                // 初次同步失败才能展示 catalog_failed。撤销或重连更新了版本时不覆盖较新状态。
                if catalog::sync_snapshot(&key.0, state.clone()).await.is_err() {
                    state.status = "catalog_failed".into();
                    let _ = state.store(&key.0, state.revision);
                }
            } else {
                let _ = poll(&key.0, &key.1).await;
            }
            if let Ok(mut active) = POLLING.lock() {
                active.remove(&key);
            }
        });
    }
    Ok(())
}

fn error_code(data: &Value) -> &str {
    data["error"]
        .as_str()
        .or_else(|| data["error"]["code"].as_str())
        .or_else(|| data["error"]["error"].as_str())
        .or_else(|| data["error_code"].as_str())
        .unwrap_or("")
}

fn accept(dir: &Path, state: &mut Snapshot, raw: &Value) -> Result<()> {
    let base = raw["base_url"].as_str().unwrap_or("").trim_end_matches('/');
    if !successful(raw)
        || base != format!("{}/v1", state.authorization_origin)
        || raw["market"] != "enterprise"
        || raw["group"] != "enterprise"
    {
        return Err(unavailable());
    }
    let key = raw["api_key"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(unavailable)?;
    state.account = account(&raw["account"])?;
    state.token_id = connection::identity(&raw["token_id"]).ok_or_else(unavailable)?;
    state.key_name = raw["key_name"]
        .as_str()
        .filter(|s| s.len() <= 256 && !s.contains("://") && !s.chars().any(char::is_control))
        .unwrap_or("")
        .to_owned();
    let code = &state.device.as_ref().ok_or_else(unavailable)?.device_code;
    if [code.as_str(), key]
        .iter()
        .any(|secret| state.account.to_string().contains(secret) || state.key_name.contains(secret))
    {
        return Err(unavailable());
    }
    state.market = "enterprise".into();
    state.group = "enterprise".into();
    state.provider_base_url = state.authorization_origin.clone();
    state.encrypted_api_key = crypto::encrypt(dir, key).map_err(AppError::internal)?;
    balance(state, raw);
    Ok(())
}

async fn poll(dir: &Path, expected_device: &str) -> Result<()> {
    let mut ack_failures = 0;
    loop {
        let mut state = Snapshot::load(dir)?;
        let Some(device) = state.device.clone() else {
            return Ok(());
        };
        if state.status != "pending" || sha256_hex(&device.device_code) != expected_device {
            return Ok(());
        }
        if !valid_pending(&state) {
            return Snapshot::empty("expired").store(dir, state.revision);
        }
        let confirming = !state.encrypted_api_key.is_empty();
        let path = if confirming {
            "/api/oauth/device/complete"
        } else {
            "/api/oauth/device/token"
        };
        let result = call(
            &state.authorization_origin,
            Method::POST,
            path,
            None,
            Some(message(&device.device_code)),
        )
        .await;
        let mut delay = device.interval_seconds.clamp(1, 3600);
        if let Ok((http, data)) = result {
            match error_code(&data) {
                "expired_token" | "expired" | "invalid_request" => {
                    return Snapshot::empty("expired").store(dir, state.revision);
                }
                "access_denied" | "denied" | "rejected" => {
                    return Snapshot::empty("rejected").store(dir, state.revision);
                }
                "slow_down" => {
                    delay = (delay + 5).min(3600);
                    if let Some(pending) = state.device.as_mut() {
                        pending.interval_seconds = delay;
                    }
                    state.store(dir, state.revision)?;
                }
                "authorization_pending" => {}
                _ if http == 200 && confirming && successful(&data) && data["success"] == true => {
                    state.acked = true;
                    state.device = None;
                    state.status = "connecting".into();
                    state.store(dir, state.revision)?;
                    return resume(dir, &state);
                }
                _ if http == 200 && !confirming => {
                    if accept(dir, &mut state, &data).is_err() {
                        return Snapshot::empty("rejected").store(dir, state.revision);
                    }
                    state.store(dir, state.revision)?;
                    continue;
                }
                _ if (400..500).contains(&http) && http != 429 => {
                    return Snapshot::empty("rejected").store(dir, state.revision);
                }
                _ => {}
            }
        }
        if confirming {
            ack_failures += 1;
            if ack_failures >= 5 {
                state.status = "store_error".into();
                return state.store(dir, state.revision);
            }
        }
        let remaining = DateTime::parse_from_rfc3339(&device.expires_at)
            .map(|at| {
                (at.with_timezone(&Utc) - Utc::now())
                    .to_std()
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        tokio::time::sleep(Duration::from_secs(delay).min(remaining)).await;
    }
}
