//! UI grants are separate from account login, delegated clients and the built-in host.
use crate::{ApiError, ApiResult, AppState, ok, routes_operations, security};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, Method},
    middleware::Next,
    response::Response,
};
use beeftv_agent::ui_sessions::UI_TTL_SECONDS;
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::repo_turns;
use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use std::net::SocketAddr;

const UI: &str = "x-beeftv-ui-session";
const CLIENT: &str = "x-beeftv-client";
const HOST: &str = "x-beeftv-agent-token";
const TURN: &str = "x-beeftv-agent-turn";

#[derive(Clone, Copy)]
pub(crate) struct Scope {
    pub read_only: bool,
}

fn denied() -> ApiError {
    AppError::forbidden("助手凭据无效或已过期，请刷新后重试").into()
}
fn value<'a>(headers: &'a HeaderMap, key: &str) -> &'a str {
    let mut all = headers.get_all(key).iter();
    let v = all
        .next()
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim();
    if all.next().is_some() { "" } else { v }
}

fn binding(s: &AppState, h: &HeaderMap) -> Result<String, ApiError> {
    if s.security.require_auth {
        security::extract_session_token(h, true).ok_or_else(denied)
    } else {
        Ok(s.workspace_id.clone())
    }
}

pub(crate) fn same_origin(h: &HeaderMap, local: bool) -> bool {
    let origin = value(h, "origin");
    if h.contains_key("sec-fetch-site") && value(h, "sec-fetch-site") == "cross-site" {
        return false;
    }
    if !h.contains_key("origin") {
        return true;
    }
    let host = value(h, "host");
    if host.is_empty() || origin.is_empty() {
        return false;
    }
    if ["http", "https"]
        .iter()
        .any(|scheme| format!("{scheme}://{host}").eq_ignore_ascii_case(origin))
    {
        return true;
    }
    !local
        && std::env::var("CANVAS_CORS_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .any(|v| v.trim().eq_ignore_ascii_case(origin) && v.trim() != "*")
}

fn local_request(req: &Request) -> bool {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback());
    let h = req.headers();
    let Ok(host) = value(h, "host").parse::<axum::http::uri::Authority>() else {
        return false;
    };
    peer && matches!(host.host(), "localhost" | "127.0.0.1" | "[::1]" | "::1")
        && !h.contains_key("x-forwarded-for")
        && !h.contains_key("forwarded")
        && same_origin(h, true)
}

pub(crate) async fn issue(State(s): State<AppState>, req: Request) -> ApiResult<Value> {
    let h = req.headers();
    if [CLIENT, HOST, TURN, UI, "x-beeftv-assistant-host"]
        .iter()
        .any(|k| h.contains_key(*k))
        || !same_origin(h, !s.security.require_auth)
    {
        return Err(denied());
    }
    let owner = routes_operations::owner_matches(&s, h);
    let desktop = s.agent.desktop
        && value(h, "sec-fetch-site") == "same-origin"
        && !value(h, "origin").is_empty();
    let dev = std::env::var("BEEFTV_UI_BOOTSTRAP").as_deref() == Ok("1");
    if !s.security.require_auth && !(local_request(&req) && (owner || desktop || dev)) {
        return Err(denied());
    }
    let token = s.agent.ui_sessions.issue(&binding(&s, h)?)?;
    Ok(ok(
        json!({"token":token,"expiresAt":(Utc::now()+TimeDelta::seconds(UI_TTL_SECONDS as i64)).to_rfc3339(),
       "scope":"workspace:read-write","bootstrap":{"ownerToken":owner,"desktopShell":desktop,"devBootstrap":dev && !s.security.require_auth}}),
    ))
}

pub(crate) fn require_ui(s: &AppState, h: &HeaderMap) -> Result<(), ApiError> {
    if [CLIENT, HOST, TURN, "x-beeftv-assistant-host"]
        .iter()
        .any(|k| h.contains_key(*k))
        || !s.agent.ui_sessions.accepts(value(h, UI), &binding(s, h)?)
    {
        return Err(AppError::forbidden("助手临时授权已失效，请重新读取")
            .with_reason(beeftv_core::ErrorReason::Custom(
                "assistant_ui_session_expired".into(),
            ))
            .into());
    }
    Ok(())
}

fn host_matches(s: &AppState, h: &HeaderMap) -> bool {
    if [UI, CLIENT, "x-beeftv-owner", "x-beeftv-assistant-host"]
        .iter()
        .any(|k| h.contains_key(*k))
    {
        return false;
    }
    let provided = value(h, HOST);
    let path = s.db.data_dir().join("agent_host_token");
    if provided.len() < 32
        || provided.len() > 256
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 512)
    {
        return false;
    }
    std::fs::read_to_string(path).is_ok_and(|v| sha256_hex(v.trim()) == sha256_hex(provided))
}

pub(crate) async fn turn_scope(
    s: &AppState,
    h: &HeaderMap,
) -> Result<(String, String, bool), ApiError> {
    if !host_matches(s, h) || value(h, TURN).is_empty() {
        return Err(denied());
    }
    let t = repo_turns::get(s.db.pool(), &s.workspace_id, value(h, TURN))
        .await
        .map_err(|_| denied())?;
    if t.status != "running" || t.intent_revoked {
        return Err(denied());
    }
    Ok((t.id, t.canvas_id, t.permission_mode == "read-only"))
}

pub(crate) async fn guard(
    State(s): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let path = req.uri().path();
    if !path.starts_with("/assistant/") {
        return Ok(next.run(req).await);
    }
    let h = req.headers();
    if !same_origin(h, !s.security.require_auth) {
        return Err(denied());
    }
    // This marker is installed only after the separate system-settings permission check.
    if path == "/assistant/settings"
        && req
            .extensions()
            .get::<crate::access::SystemModels>()
            .is_some()
        && ![CLIENT, HOST, TURN].iter().any(|k| h.contains_key(*k))
    {
        return Ok(next.run(req).await);
    }
    if matches!(
        path,
        "/assistant/ui-session" | "/assistant/status" | "/assistant/health"
    ) {
        return Ok(next.run(req).await);
    }
    if path.starts_with("/assistant/runtime/") {
        if !local_request(&req) || !host_matches(&s, h) {
            return Err(denied());
        }
        return Ok(next.run(req).await);
    }
    let read_only = if h.contains_key(CLIENT) {
        if !local_request(&req)
            || [UI, HOST, TURN, "x-beeftv-owner", "x-beeftv-assistant-host"]
                .iter()
                .any(|k| h.contains_key(*k))
            || path.ends_with("/approve")
            || path.ends_with("/run")
            || path.ends_with("/production")
            || path.ends_with("/reject")
            || path.ends_with("/restart")
            || path == "/assistant/settings"
        {
            return Err(denied());
        }
        routes_operations::client_readonly(&s, h).await?
    } else {
        require_ui(&s, h)?;
        false
    };
    if read_only && !matches!(*req.method(), Method::GET | Method::HEAD) {
        return Err(AppError::forbidden("此助手客户端只有读取权限").into());
    }
    req.extensions_mut().insert(Scope { read_only });
    Ok(next.run(req).await)
}
