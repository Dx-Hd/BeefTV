//! 官方算力的授权、目录、钱包与余额核对。连接改变不会触发任何推理任务。

mod catalog;
mod device;
mod topup;
#[cfg(test)]
mod tests;

use crate::{ApiResult, AppState, access::SystemModels, ok};
use axum::{
    Extension,
    extract::{Query, State},
    routing::{get, post},
};
use beeftv_core::{
    AppError, Result,
    connection::{self, Snapshot},
};
use beeftv_providers::{client::SafeHttpClient, outbound::OutboundPolicy};
use futures::StreamExt;
use reqwest::{
    Method,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) use catalog::{cached_catalog, current_fingerprints, project_catalog, refresh_catalog};

type System = Option<Extension<SystemModels>>;

fn directory(state: &AppState, system: System) -> PathBuf {
    system.map_or_else(|| state.db.data_dir().to_owned(), |Extension(s)| s.0)
}

fn unavailable() -> AppError {
    AppError::new(502, "官方算力服务没有返回有效响应")
}

fn successful(data: &Value) -> bool {
    data.is_object()
        && data["success"] != false
        && (data["error"].is_null() || data["error"] == "")
        && (data["error_code"].is_null() || data["error_code"] == "" || data["error_code"] == 0)
}

async fn call(
    origin: &str,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Result<(u16, Value)> {
    if origin != connection::origin()? {
        return Err(AppError::conflict("算力服务地址已变化，请重新连接"));
    }
    let client = SafeHttpClient::new(OutboundPolicy {
        allow_private_upstreams: origin != connection::PRODUCTION,
        allowed_private_hosts: Vec::new(),
    })
    .and_then(|client| client.for_origin(origin))
    .map_err(|_| unavailable())?;
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(key) = bearer {
        let mut secret =
            HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| unavailable())?;
        secret.set_sensitive(true);
        headers.insert(AUTHORIZATION, secret);
    }
    let bytes = if let Some(content) = body {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Some(serde_json::to_vec(&content).map_err(AppError::internal)?)
    } else {
        None
    };
    let max = if matches!(path, "/v1/models" | "/api/enterprise/catalog") {
        4 << 20
    } else {
        1 << 20
    };
    let request = async {
        let response = client
            .send_json(method, &format!("{origin}{path}"), headers, bytes)
            .await
            .map_err(|_| unavailable())?;
        let code = response.status().as_u16();
        let mut stream = response.bytes_stream();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| unavailable())?;
            if data.len() + chunk.len() > max {
                return Err(unavailable());
            }
            data.extend_from_slice(&chunk);
        }
        Ok((code, serde_json::from_slice(&data).unwrap_or(Value::Null)))
    };
    let seconds = match path {
        "/v1/beeftv/topup/checkout" => 20,
        "/v1/beeftv/topup/info" => 15,
        _ => 12,
    };
    tokio::time::timeout(Duration::from_secs(seconds), request)
        .await
        .map_err(|_| unavailable())?
}

fn summary(dir: &Path, state: &Snapshot) -> Result<Value> {
    let has = state.acked && matches!(state.status.as_str(), "connected" | "catalog_failed");
    let mut value = json!({
        "state":state.status, "hasCredential":has, "catalogFailed":state.status=="catalog_failed",
        "balance":"unknown"
    });
    if has {
        let cred = state.credential(dir)?;
        value["credentialRef"] = json!("beeftv");
        value["market"] = json!(state.market);
        value["tokenId"] = json!(cred.token_id);
        value["keyName"] = json!(state.key_name);
        value["account"] = device::account(&state.account)?;
        value["balance"] = json!(state.balance);
        value["balanceCny"] = json!(state.balance_cny);
        value["walletUrl"] = json!(format!("{}/console/topup", cred.base_url));
        value["connectedAt"] = json!(state.connected_at);
        if value.to_string().contains(&cred.api_key) {
            return Err(unavailable());
        }
    } else if state.status == "pending"
        && let Some(device) = &state.device
    {
        let uri = if device.verification_uri_complete.is_empty() {
            &device.verification_uri
        } else {
            &device.verification_uri_complete
        };
        device::verify_uri(&connection::origin()?, uri, &device.device_code)?;
        value["userCode"] = json!(device.user_code);
        value["verificationUri"] = json!(uri);
        value["expiresAt"] = json!(device.expires_at);
    }
    Ok(value)
}

#[derive(Deserialize)]
struct StatusQuery {
    refresh: Option<String>,
}

async fn status(
    State(app): State<AppState>,
    system: System,
    Query(query): Query<StatusQuery>,
) -> ApiResult<Value> {
    let dir = directory(&app, system);
    let mut state = Snapshot::load(&dir)?;
    if state.status == "pending" && !device::valid_pending(&state) {
        let mut expired = Snapshot::empty("expired");
        expired.store(&dir, state.revision)?;
        state = expired;
    }
    if query.refresh.as_deref() == Some("1") {
        if state.status == "connecting" {
            return Err(AppError::conflict("正在同步官方算力目录").into());
        }
        let cred = state.credential(&dir)?;
        let (code, view) = call(
            &cred.base_url,
            Method::GET,
            "/v1/beeftv/connection",
            Some(&cred.api_key),
            None,
        )
        .await?;
        if matches!(code, 401 | 403) {
            let mut revoked = Snapshot::empty("revoked");
            revoked.store(&dir, state.revision)?;
            return Err(AppError::conflict("官方算力授权已失效，请重新连接").into());
        }
        if code != 200
            || !successful(&view)
            || (!view["market"].is_null() && view["market"] != "enterprise")
        {
            return Err(unavailable().into());
        }
        if !view["account"]["id"].is_null() {
            let new_account = device::account(&view["account"])?;
            if new_account["id"] != cred.account_id {
                return Err(unavailable().into());
            }
            state.account = new_account;
        }
        if (!view["token_id"].is_null()
            && connection::identity(&view["token_id"]).as_deref() != Some(cred.token_id.as_str()))
            || !device::balance(&mut state, &view)
        {
            return Err(unavailable().into());
        }
        let view = summary(&dir, &state)?;
        state.store(&dir, state.revision)?;
        return Ok(ok(view));
    }
    if matches!(state.status.as_str(), "pending" | "connecting") {
        device::resume(&dir, &state)?;
    }
    Ok(ok(summary(&dir, &state)?))
}

async fn start(State(app): State<AppState>, system: System) -> ApiResult<Value> {
    let dir = directory(&app, system);
    let mut current = Snapshot::load(&dir)?;
    if current.status == "connecting" && current.acked {
        device::resume(&dir, &current)?;
        return Ok(ok(summary(&dir, &current)?));
    }
    if current.status == "connected" && current.catalog.is_some() {
        return Ok(ok(summary(&dir, &current)?));
    }
    if current.acked && matches!(current.status.as_str(), "catalog_failed" | "connected") {
        refresh_catalog(&dir).await?;
        return Ok(ok(summary(&dir, &Snapshot::load(&dir)?)?));
    }
    if current.status == "store_error"
        && !current.encrypted_api_key.is_empty()
        && device::valid_pending(&current)
    {
        // 远端确认暂时失败，重用已保存的授权，不再请求一次新的设备授权。
        current.status = "pending".into();
        current.store(&dir, current.revision)?;
    }
    let pending = if current.status == "pending" && device::valid_pending(&current) {
        current
    } else {
        device::request(&dir, current.revision).await?
    };
    let response = summary(&dir, &pending)?;
    device::resume(&dir, &pending)?;
    Ok(ok(response))
}

async fn cancel(State(app): State<AppState>, system: System) -> ApiResult<Value> {
    let dir = directory(&app, system);
    let current = Snapshot::load(&dir)?;
    if !matches!(current.status.as_str(), "pending" | "store_error") || current.acked {
        return Ok(ok(summary(&dir, &current)?));
    }
    let mut cancelled = Snapshot::empty("cancelled");
    cancelled.store(&dir, current.revision)?;
    device::cancel_remote(&current).await?;
    Ok(ok(summary(&dir, &cancelled)?))
}

async fn disconnect(State(app): State<AppState>, system: System) -> ApiResult<Value> {
    let dir = directory(&app, system);
    let current = Snapshot::load(&dir)?;
    let mut disconnected = Snapshot::empty("disconnected");
    disconnected.store(&dir, current.revision)?;
    if current.acked && !current.encrypted_api_key.is_empty() {
        let cred = current.credential(&dir)?;
        let revoked = call(
            &cred.base_url,
            Method::DELETE,
            "/v1/beeftv/connection",
            Some(&cred.api_key),
            None,
        )
        .await;
        if !matches!(revoked, Ok((200 | 204 | 401, _))) {
            return Err(
                AppError::conflict("本地已断开，远端撤销结果未确认，请核对官方账号").into(),
            );
        }
    } else if matches!(current.status.as_str(), "pending" | "store_error") {
        device::cancel_remote(&current).await?;
    }
    Ok(ok(summary(&dir, &disconnected)?))
}

async fn models(State(app): State<AppState>, system: System) -> ApiResult<Value> {
    let result = refresh_catalog(&directory(&app, system)).await?;
    Ok(ok(json!({"models":result["models"]})))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/beeftv/connection", get(status))
        .route("/beeftv/connection/start", post(start))
        .route("/beeftv/connection/cancel", post(cancel))
        .route("/beeftv/connection/disconnect", post(disconnect))
        .route("/beeftv/connection/models", post(models))
        .merge(topup::routes())
}
