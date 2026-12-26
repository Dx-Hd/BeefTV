use super::*;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::{HeaderMap, request::Parts};
use beeftv_core::password::{constant_time_eq, sha256_hex};
use std::net::SocketAddr;

#[derive(Clone)]
pub(super) struct Actor {
    pub kind: &'static str,
    pub id: String,
    pub label: String,
    pub approval: String,
    pub read_only: bool,
    pub turn: String,
    pub canvas: String,
    pub permission: String,
}

impl Actor {
    pub async fn assistant(s: &AppState, turn: &str, canvas: &str) -> Result<Self> {
        let mode = db::turn_mode(s.db.pool(), &s.workspace_id, turn, canvas).await?;
        if !matches!(mode.as_str(), "canvas" | "read-only" | "full-access") {
            return Err(issue(403, "scope_denied", "该轮操作已失效或画布不匹配"));
        }
        Ok(Self {
            kind: "assistant",
            id: "assistant-host".into(),
            label: "assistant-host".into(),
            approval: "ask".into(),
            read_only: mode == "read-only",
            permission: mode,
            turn: turn.into(),
            canvas: canvas.into(),
        })
    }
    pub fn mode(&self) -> Option<&str> {
        (self.kind == "assistant").then_some(self.permission.as_str())
    }
    pub fn owner(&self) -> bool {
        self.kind == "manual" && self.id == "owner"
    }
}

pub(super) fn header<'a>(h: &'a HeaderMap, key: &str) -> &'a str {
    h.get(key)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim()
}

pub(crate) fn owner_matches(s: &AppState, headers: &HeaderMap) -> bool {
    let token = header(headers, "x-beeftv-owner");
    if token.is_empty()
        || headers.get_all("x-beeftv-owner").iter().count() != 1
        || [
            "x-beeftv-client",
            "x-beeftv-agent-token",
            "x-beeftv-agent-turn",
            "x-beeftv-assistant-host",
            "x-beeftv-assistant-turn",
        ]
        .iter()
        .any(|k| headers.contains_key(*k))
    {
        return false;
    }
    let path = s.db.data_dir().join("agent_owner_token");
    std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 4096)
        && std::fs::read_to_string(path)
            .is_ok_and(|expected| constant_time_eq(expected.trim(), token))
}

pub(super) fn bad_client() -> ApiError {
    issue(403, "unknown_client", "客户端身份未登记、已撤销或凭据错误")
}

pub(super) fn credentials(h: &HeaderMap) -> Result<(&str, &str)> {
    let id = header(h, "x-beeftv-client");
    let bearer = header(h, "authorization")
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(bad_client)?;
    if id.is_empty()
        || id.len() > 128
        || bearer.len() > 4096
        || [
            "x-beeftv-owner",
            "x-beeftv-session",
            "x-beeftv-agent-token",
            "x-beeftv-agent-turn",
            "x-beeftv-turn-id",
            "x-beeftv-assistant-host",
            "x-beeftv-assistant-turn",
            "x-beeftv-ui-session",
            "x-dxtv-personal-account",
            "x-dxtv-account",
        ]
        .iter()
        .any(|k| h.contains_key(*k))
        || h.get_all("authorization").iter().count() != 1
        || h.get_all("x-beeftv-client").iter().count() != 1
    {
        return Err(bad_client());
    }
    Ok((id, bearer))
}

async fn find_client(s: &AppState, h: &HeaderMap) -> Result<Actor, ApiError> {
    let (id, bearer) = credentials(h)?;
    let active = registrations(s, Some(id))
        .await?
        .into_iter()
        .find(|c| c["id"] == id)
        .ok_or_else(bad_client)?;
    if !constant_time_eq(text(&active, "tokenHash"), &sha256_hex(bearer)) {
        return Err(bad_client());
    }
    external_actor(
        id,
        text(&active, "label"),
        text(&active, "mode"),
        text(&active, "approvalMode"),
    )
}

pub(super) fn external_actor(id: &str, label: &str, mode: &str, approval: &str) -> Result<Actor> {
    if label.is_empty() {
        return Err(bad_client());
    }
    if !matches!(mode, "read-write" | "read-only") || !matches!(approval, "caller" | "ask" | "auto")
    {
        return Err(bad_client());
    }
    Ok(Actor {
        kind: "external",
        id: id.to_owned(),
        label: label.into(),
        approval: approval.into(),
        read_only: mode == "read-only",
        turn: String::new(),
        canvas: String::new(),
        permission: String::new(),
    })
}

pub(crate) async fn client_readonly(s: &AppState, h: &HeaderMap) -> Result<bool, ApiError> {
    Ok(find_client(s, h).await?.read_only)
}

pub(super) async fn registrations(s: &AppState, id: Option<&str>) -> Result<Vec<Value>, ApiError> {
    let mut clients = db::clients::clients(s.db.pool(), &s.workspace_id, "", id).await?;
    let path = s.db.data_dir().join("agent_clients.json");
    if tokio::fs::symlink_metadata(&path)
        .await
        .is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024)
    {
        let bytes = tokio::fs::read(path).await.map_err(AppError::internal)?;
        let rows: Vec<Value> = serde_json::from_slice(&bytes).map_err(|_| bad_client())?;
        let revoked = db::clients::revoked_ids(s.db.pool(), &s.workspace_id).await?;
        for item in rows {
            if !item["revokedAt"].is_null()
                || revoked.iter().any(|k| item["id"] == k.as_str())
                || id.is_some_and(|k| item["id"] != k)
                || clients.iter().any(|v| v["id"] == item["id"])
            {
                continue;
            }
            let mut entry = json!({});
            for key in [
                "id",
                "label",
                "kind",
                "mode",
                "approvalMode",
                "createdAt",
                "lastUsedAt",
            ] {
                if let Some(v) = item.get(key) {
                    entry[key] = v.clone()
                }
            }
            if text(&entry, "approvalMode").is_empty() {
                entry["approvalMode"] = json!("caller")
            }
            if id.is_some() {
                entry["tokenHash"] = item["tokenHash"].clone()
            }
            clients.push(entry)
        }
    }
    Ok(clients)
}

pub(super) fn local(parts: &Parts) -> bool {
    if parts.headers.get_all("host").iter().count() > 1
        || parts.headers.get_all("origin").iter().count() > 1
        || header(&parts.headers, "sec-fetch-site") == "cross-site"
    {
        return false;
    }
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>();
    if peer.is_some_and(|p| !p.0.ip().is_loopback()) {
        return false;
    }
    let authority = header(&parts.headers, "host");
    if authority.is_empty() {
        return peer.is_none() && !parts.headers.contains_key("origin");
    }
    let Ok(host) = authority.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    if !matches!(
        host.host().to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "[::1]" | "::1"
    ) {
        return false;
    }
    let origin = header(&parts.headers, "origin");
    if origin.is_empty() {
        return !parts.headers.contains_key("origin");
    }
    let same = ["http://", "https://"]
        .iter()
        .any(|scheme| origin.eq_ignore_ascii_case(&format!("{scheme}{authority}")));
    same || std::env::var("CANVAS_CORS_ORIGINS").ok().is_some_and(|s| {
        s.split(',').any(|v| {
            v.trim()
                .trim_end_matches('/')
                .eq_ignore_ascii_case(origin.trim_end_matches('/'))
        })
    })
}

impl FromRequestParts<AppState> for Actor {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, Self::Rejection> {
        if let Some(actor) = parts.extensions.get::<Self>() {
            return Ok(actor.clone());
        }
        let h = &parts.headers;
        let has_client = h.contains_key("x-beeftv-client");
        let host = h.contains_key("x-beeftv-agent-token") || h.contains_key("x-beeftv-agent-turn");
        let owner = h.contains_key("x-beeftv-owner");
        if h.contains_key("x-beeftv-assistant-host")
            || h.contains_key("x-beeftv-assistant-turn")
            || h.contains_key("x-beeftv-turn-id")
            || [host, owner, has_client].iter().filter(|v| **v).count() > 1
        {
            return Err(issue(
                403,
                "permission_denied",
                "不能混用客户端、宿主或回合身份",
            ));
        }
        if (host || owner || has_client || !s.security.require_auth) && !local(parts) {
            return Err(issue(
                403,
                "permission_denied",
                "非本机操作请求或来源不可信",
            ));
        }
        if host {
            let (turn, canvas, _) = crate::assistant_access::turn_scope(s, h).await?;
            return Self::assistant(s, &turn, &canvas).await;
        }
        if has_client {
            return find_client(s, h).await;
        }
        if (owner && !owner_matches(s, h))
            || (!s.security.require_auth && h.contains_key("authorization"))
        {
            return Err(bad_client());
        }
        Ok(Self {
            kind: "manual",
            id: if owner { "owner" } else { "ui" }.into(),
            label: if owner { "owner" } else { "ui" }.into(),
            approval: "caller".into(),
            read_only: false,
            turn: String::new(),
            canvas: String::new(),
            permission: String::new(),
        })
    }
}

pub(super) async fn register(
    State(s): State<AppState>,
    actor: Actor,
    Json(input): Json<Value>,
) -> ApiResult<Value> {
    if !actor.owner() {
        return Err(issue(
            403,
            "owner_required",
            "登记外部客户端需要本机 owner 凭据",
        ));
    }
    let (client, token) = new_client(input, false)?;
    db::clients::add_client(
        s.db.pool(),
        &s.workspace_id,
        "",
        &client,
        &sha256_hex(&token),
    )
    .await?;
    Ok(ok(json!({"client":client,"token":token})))
}

pub(super) fn new_client(input: Value, manual: bool) -> Result<(Value, String)> {
    if !input.is_object()
        || ["kind", "mode", "approvalMode", "label"]
            .iter()
            .any(|k| input.get(*k).is_some_and(|v| !v.is_string()))
    {
        return Err(AppError::bad_request("客户端登记参数格式错误").into());
    }
    let mode = match text(&input, "mode") {
        "" if manual => "read-only",
        "" | "read-write" => "read-write",
        "read-only" => "read-only",
        _ => return Err(AppError::bad_request("客户端权限无效").into()),
    };
    let approval = match text(&input, "approvalMode") {
        "" | "caller" => "caller",
        "ask" => "ask",
        "auto" if !manual => "auto",
        _ => return Err(AppError::bad_request("审批方式无效").into()),
    };
    let kind = match text(&input, "kind") {
        k @ ("codex" | "claude" | "claude-desktop" | "cursor" | "other") => k,
        _ if !manual => "other",
        _ => return Err(AppError::bad_request("客户端类型无效").into()),
    };
    let label = if text(&input, "label").is_empty() {
        kind
    } else {
        text(&input, "label")
    };
    if label.chars().count() > 120 || label.chars().any(char::is_control) {
        return Err(AppError::bad_request("客户端名称无效").into());
    }
    let id = Uuid::new_v4().simple().to_string();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let client = json!({"id":id,"mode":mode,"kind":kind,"approvalMode":approval,"label":label,"createdAt":chrono::Utc::now().to_rfc3339(),"lastUsedAt":null});
    Ok((client, token))
}

pub(super) async fn list(State(s): State<AppState>, actor: Actor) -> ApiResult<Value> {
    if !actor.owner() {
        return Err(issue(
            403,
            "owner_required",
            "查看客户端需要本机 owner 凭据",
        ));
    }
    Ok(ok(json!({"clients":registrations(&s,None).await?})))
}
