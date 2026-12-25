//! 原生 Rust Durable Assistant HTTP 与 SSE 游标续传路由（统一挂载在 `/api/assistant/*`，不再注册旧 `/agent/*`）。
//!
//! 关键可靠性修复：`session_events` 先订阅实时 broadcast 通道、再查询数据库 backlog，并过滤 `ev.seq <= max_backlog_seq`，彻底消除漏事件窗口。

use crate::{ok, ApiError, ApiResult, AppState, ListQuery};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
    Json, Router,
};
use beeftv_agent::AgentTurnReply;
use beeftv_db::models::{AgentMessageRow, AgentProposalRow, AgentSessionRow};
use futures::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt as _;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionRequest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    canvas_project_id: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    max_budget_cents: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageRequest {
    content: String,
}

#[derive(Debug, Deserialize)]
struct CursorQuery {
    #[serde(default)]
    after: Option<i64>,
}

async fn assistant_status() -> ApiResult<Value> {
    let host_url = std::env::var("CANVAS_ASSISTANT_HOST_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(ok(json!({
        "available": true,
        "runtime": "rust-durable",
        "hostUrl": host_url
    })))
}

async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Vec<AgentSessionRow>> {
    let items = state.agent.list_sessions(query.page_size).await?;
    Ok(ok(items))
}

async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> ApiResult<AgentSessionRow> {
    let item = state
        .agent
        .create_session(
            req.title,
            req.canvas_project_id,
            req.provider,
            req.model,
            req.max_budget_cents,
        )
        .await?;
    Ok(ok(item))
}

async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<AgentSessionRow> {
    let item = state.agent.get_session(&id).await?;
    Ok(ok(item))
}

async fn list_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<CursorQuery>,
) -> ApiResult<Vec<AgentMessageRow>> {
    let items = state
        .agent
        .list_messages_after(&id, query.after.unwrap_or(0))
        .await?;
    Ok(ok(items))
}

async fn send_message(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> ApiResult<AgentTurnReply> {
    let reply = state.agent.send_message(&id, req.content).await?;
    Ok(ok(reply))
}

async fn session_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<CursorQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let header_cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok());
    let after = query.after.or(header_cursor).unwrap_or(0);

    // 先订阅实时流再读取数据库历史，再按 seq 去重，彻底杜绝窗口期漏事件
    let rx = state.agent.subscribe_events(&id).await;
    let backlog = state.agent.list_messages_after(&id, after).await?;
    let max_backlog_seq = backlog.iter().map(|m| m.seq).max().unwrap_or(after);

    let initial = futures::stream::iter(backlog.into_iter().map(|msg| {
        Ok(Event::default()
            .id(msg.seq.to_string())
            .event("message")
            .data(serde_json::to_string(&msg).unwrap_or_default()))
    }));

    let live = BroadcastStream::new(rx).filter_map(move |item| match item {
        Ok(ev) if ev.seq > max_backlog_seq || ev.event != "message" => Some(Ok(Event::default()
            .id(ev.seq.to_string())
            .event(ev.event)
            .data(ev.data))),
        _ => None,
    });

    Ok(Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    ))
}

async fn list_proposals(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Vec<AgentProposalRow>> {
    let items = state.agent.list_proposals(&id).await?;
    Ok(ok(items))
}

async fn approve_proposal(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<AgentProposalRow> {
    let item = state.agent.approve_proposal(&id).await?;
    Ok(ok(item))
}

async fn reject_proposal(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<AgentProposalRow> {
    let item = state.agent.reject_proposal(&id).await?;
    Ok(ok(item))
}

async fn list_tools() -> ApiResult<Value> {
    Ok(ok(json!({ "tools": beeftv_agent::public_tool_catalog() })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionSkillsRequest {
    #[serde(default)]
    skill_ids: Vec<String>,
}

async fn get_session_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let skill_ids = state.agent.get_pinned_skill_ids(&id).await?;
    Ok(ok(json!({ "skillIds": skill_ids })))
}

async fn set_session_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetSessionSkillsRequest>,
) -> ApiResult<Value> {
    let skill_ids = state.agent.set_pinned_skill_ids(&id, req.skill_ids).await?;
    Ok(ok(json!({ "skillIds": skill_ids })))
}

const ASSISTANT_SETTINGS_KEY: &str = "assistant_settings";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssistantSettingsPayload {
    #[serde(default)]
    skill_script_auto_run: bool,
}

async fn get_assistant_settings(State(state): State<AppState>) -> ApiResult<Value> {
    let raw = beeftv_db::repo::get_system_setting(state.db.pool(), ASSISTANT_SETTINGS_KEY).await?;
    let val = raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "skillScriptAutoRun": false }));
    Ok(ok(val))
}

async fn update_assistant_settings(
    State(state): State<AppState>,
    Json(req): Json<AssistantSettingsPayload>,
) -> ApiResult<Value> {
    let val = json!({ "skillScriptAutoRun": req.skill_script_auto_run });
    beeftv_db::repo::put_system_setting(
        state.db.pool(),
        ASSISTANT_SETTINGS_KEY,
        &val.to_string(),
        &state.workspace_id,
    )
    .await?;
    Ok(ok(val))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/assistant/status", get(assistant_status))
        .route(
            "/assistant/settings",
            get(get_assistant_settings).patch(update_assistant_settings),
        )
        .route("/assistant/tools", get(list_tools))
        .route(
            "/assistant/sessions",
            get(list_sessions).post(create_session),
        )
        .route("/assistant/sessions/{id}", get(get_session))
        .route(
            "/assistant/sessions/{id}/skills",
            get(get_session_skills).put(set_session_skills),
        )
        .route(
            "/assistant/sessions/{id}/messages",
            get(list_messages).post(send_message),
        )
        .route("/assistant/sessions/{id}/events", get(session_events))
        .route("/assistant/sessions/{id}/proposals", get(list_proposals))
        .route(
            "/assistant/proposals/{id}/approve",
            post(approve_proposal),
        )
        .route("/assistant/proposals/{id}/reject", post(reject_proposal))
}
