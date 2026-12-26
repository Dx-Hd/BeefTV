use super::*;
use axum::http::HeaderMap;
use beeftv_core::crypto;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use transport::Market;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    #[serde(default)]
    owner: String,
    endpoint: String,
    #[serde(default)]
    device_code: String,
    #[serde(default)]
    access_token: String,
    expires_at: DateTime<Utc>,
}

fn needed() -> Failure {
    err(
        401,
        "publishing_authorization_required",
        "请先连接技能投稿账号",
    )
}
fn corrupt() -> Failure {
    err(
        409,
        "market_credentials_unavailable",
        "投稿授权信息无法读取，请重新连接",
    )
}
fn secret(value: &str) -> bool {
    !value.is_empty() && value.len() <= 8192 && value.bytes().all(|b| b.is_ascii_graphic())
}
fn expiration(data: &Value) -> Result<(i64, DateTime<Utc>)> {
    let secs = data["expiresIn"]
        .as_i64()
        .filter(|n| (1..=365 * 86400).contains(n))
        .ok_or_else(integrity)?;
    Ok((secs, Utc::now() + chrono::Duration::seconds(secs)))
}
async fn save(s: &AppState, grant: &Grant) -> Result<()> {
    let raw = serde_json::to_string(grant).map_err(|_| corrupt())?;
    let sealed = crypto::encrypt(s.db.data_dir(), &raw).map_err(|_| corrupt())?;
    db::save_authorization(&s.db, &s.workspace_id, &sealed).await?;
    Ok(())
}
async fn read(s: &AppState, hub: &Market) -> Result<Option<Grant>> {
    let current = db::authorization(&s.db, &s.workspace_id).await?;
    let legacy = current.is_none();
    let raw = if let Some(sealed) = current {
        if sealed.is_empty() {
            return Ok(None);
        }
        crypto::decrypt(s.db.data_dir(), &sealed)
            .map_err(|_| corrupt())?
            .into_bytes()
    } else {
        let Some(bytes) = legacy::authorization(s)? else {
            return Ok(None);
        };
        bytes
    };
    if !beeftv_providers::client::validate_json_keys(&raw) {
        return Err(corrupt());
    }
    let mut grant: Grant = serde_json::from_slice(&raw).map_err(|_| corrupt())?;
    if legacy && grant.owner.is_empty() {
        grant.owner = s.workspace_id.clone();
    }
    if grant.owner != s.workspace_id
        || grant.endpoint.trim_end_matches('/') != hub.base()
        || grant.expires_at <= Utc::now()
    {
        return Ok(None);
    }
    if !matches!(
        (secret(&grant.device_code), secret(&grant.access_token)),
        (true, false) | (false, true)
    ) {
        return Err(corrupt());
    }
    if legacy {
        save(s, &grant).await?
    }
    Ok(Some(grant))
}
pub(super) async fn token(s: &AppState, hub: &Market) -> Result<String> {
    read(s, hub)
        .await?
        .map(|v| v.access_token)
        .filter(|t| secret(t))
        .ok_or_else(needed)
}

pub(super) async fn start(State(s): State<AppState>, headers: HeaderMap) -> Reply {
    crate::assistant_access::require_ui(&s, &headers)?;
    let _guard = writing(&s).await?;
    let hub = Market::configured()?;
    let data = hub
        .post(
            "authorizations",
            "",
            "",
            json!({"clientName":"BeefTV 创作助手"}),
        )
        .await?;
    let (secs, expires_at) = expiration(&data)?;
    let device = data["deviceCode"]
        .as_str()
        .filter(|s| secret(s))
        .ok_or_else(integrity)?;
    let code = data["userCode"]
        .as_str()
        .filter(|c| secret(c) && c.len() <= 128 && *c != device && !transport::sensitive(c))
        .ok_or_else(integrity)?;
    let link = data["verificationUrl"]
        .as_str()
        .filter(|url| {
            url.len() < 4096
                && hub.site_link(url)
                && !url.contains(device)
                && !transport::sensitive(url)
        })
        .ok_or_else(integrity)?;
    let interval = data["interval"].as_u64().unwrap_or(5).clamp(1, 300);
    save(
        &s,
        &Grant {
            owner: s.workspace_id.clone(),
            endpoint: hub.base().into(),
            device_code: device.into(),
            access_token: String::new(),
            expires_at,
        },
    )
    .await?;
    Ok(ok(
        json!({"userCode":code,"verificationUrl":link,"expiresIn":secs,"interval":interval,"websiteUrl":hub.website()}),
    ))
}

pub(super) async fn status(State(s): State<AppState>) -> Reply {
    let _guard = writing(&s).await?;
    let hub = Market::configured()?;
    let Some(grant) = read(&s, &hub).await? else {
        return Ok(ok(json!({"connected":false,"websiteUrl":hub.website()})));
    };
    if !grant.access_token.is_empty() {
        return Ok(ok(json!({"connected":true,"websiteUrl":hub.website()})));
    }
    let data = match hub
        .post(
            "authorizations/token",
            "",
            "",
            json!({"deviceCode":grant.device_code}),
        )
        .await
    {
        Ok(data) => data,
        Err(failure) => {
            if let ErrorReason::Custom(reason) = &failure.reason
                && matches!(reason.as_str(), "authorization_pending" | "slow_down")
            {
                return Ok(ok(
                    json!({"connected":false,"pending":true,"websiteUrl":hub.website(),"reason":reason}),
                ));
            }
            return Err(failure);
        }
    };
    let (_, expires_at) = expiration(&data)?;
    let token = data["accessToken"]
        .as_str()
        .filter(|t| secret(t))
        .ok_or_else(integrity)?;
    save(
        &s,
        &Grant {
            owner: s.workspace_id.clone(),
            endpoint: hub.base().into(),
            device_code: String::new(),
            access_token: token.into(),
            expires_at,
        },
    )
    .await?;
    Ok(ok(json!({"connected":true,"websiteUrl":hub.website()})))
}
pub(super) async fn revoke(State(s): State<AppState>, headers: HeaderMap) -> Reply {
    crate::assistant_access::require_ui(&s, &headers)?;
    let _guard = writing(&s).await?;
    let hub = Market::configured()?;
    if let Some(grant) = read(&s, &hub).await?
        && !grant.access_token.is_empty()
    {
        hub.post("authorizations/revoke", &grant.access_token, "", json!({}))
            .await?;
    }
    db::save_authorization(&s.db, &s.workspace_id, "").await?;
    Ok(ok(json!({"connected":false})))
}
pub(super) async fn submissions(State(s): State<AppState>) -> Reply {
    let _guard = writing(&s).await?;
    let hub = Market::configured()?;
    let auth = token(&s, &hub).await?;
    let data = hub.get("submissions", &auth).await?;
    if !data["items"].as_array().is_some_and(|items| {
        items.iter().all(|item| {
            item["submissionId"].as_str().is_some_and(valid_id)
                && item["metadata"].is_object()
                && item["status"].is_string()
        })
    }) {
        return Err(integrity());
    }
    Ok(ok(data))
}
