//! 原生 Rust Durable Assistant HTTP、NDJSON 与 SSE 游标续传路由（统一挂载在 `/api/assistant/*`，不再注册旧 `/agent/*`）。
//!
//! 关键可靠性保障：
//! - 完整对齐前端 `agent-assistant.ts` 与 `assistant-continuation.ts` 所需契约（`ui-session`、`status`、`host/restart`、
//!   按画布过滤的 `sessions`、`sessions/activate`、`DELETE sessions/{id}`、`history`、`chat` NDJSON 流、`cancel`、`steer`、
//!   `continuations`、`generation-orders`）
//! - 保留既有 `/assistant/sessions`（无 `canvasId`）、`/sessions/{id}/messages`、`/sessions/{id}/events`、提案审批与技能绑定接口
//! - `session_events` 先订阅实时 broadcast 通道、再查询数据库 backlog，并过滤 `ev.seq <= max_backlog_seq`，消除漏事件窗口

use crate::{ok, ApiError, ApiResult, AppState};
use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Response,
    },
    routing::{get, post},
    Json, Router,
};
use beeftv_agent::{
    AgentTurnReply, AssistantChatInput, AssistantHistoryView, DeleteSessionResult,
};
use beeftv_core::AppError;
use beeftv_db::models::{AgentMessageRow, AgentProposalRow, AgentSessionRow};
use chrono::{Duration as ChronoDuration, Utc};
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};
use tokio_stream::StreamExt as _;
use uuid::Uuid;

fn default_sessions_page_size() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionsListQuery {
    #[serde(default = "default_sessions_page_size")]
    page_size: i64,
    #[serde(default)]
    canvas_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionRequest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    canvas_project_id: String,
    #[serde(default)]
    canvas_id: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    max_budget_cents: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionResponse {
    session_id: String,
    #[serde(flatten)]
    session: AgentSessionRow,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivateSessionRequest {
    #[serde(default)]
    canvas_id: String,
    #[serde(default)]
    session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteSessionQuery {
    #[serde(default)]
    canvas_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryQuery {
    #[serde(default)]
    canvas_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CancelChatRequest {
    #[serde(default)]
    canvas_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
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

async fn issue_ui_session() -> ApiResult<Value> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let expires_at = (Utc::now() + ChronoDuration::hours(24)).to_rfc3339();
    Ok(ok(json!({
        "token": token,
        "expiresAt": expires_at
    })))
}

async fn assistant_status(State(state): State<AppState>) -> ApiResult<Value> {
    let host_url = std::env::var("CANVAS_ASSISTANT_HOST_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let model = state.agent.model_status().await;
    let mut payload = json!({
        "available": true,
        "runtime": "rust-durable",
        "hostUrl": host_url
    });
    if let Some(model_info) = model
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("model".to_string(), json!(model_info));
    }
    Ok(ok(payload))
}

async fn restart_host() -> ApiResult<Value> {
    Ok(ok(json!({ "restarted": true })))
}

async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<SessionsListQuery>,
) -> ApiResult<Value> {
    if let Some(canvas_id) = query
        .canvas_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let list = state
            .agent
            .list_canvas_sessions(canvas_id, query.page_size)
            .await?;
        return Ok(ok(serde_json::to_value(list).map_err(AppError::internal)?));
    }
    let items = state.agent.list_sessions(query.page_size).await?;
    Ok(ok(serde_json::to_value(items).map_err(AppError::internal)?))
}

async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> ApiResult<CreateSessionResponse> {
    let effective_canvas_id = if !req.canvas_project_id.trim().is_empty() {
        req.canvas_project_id.trim().to_string()
    } else {
        req.canvas_id.trim().to_string()
    };

    let item = state
        .agent
        .create_session(
            req.title,
            effective_canvas_id.clone(),
            req.provider,
            req.model,
            req.max_budget_cents,
        )
        .await?;

    if !effective_canvas_id.is_empty() {
        state
            .agent
            .set_current_session_id(&effective_canvas_id, Some(&item.id))
            .await?;
    }

    Ok(ok(CreateSessionResponse {
        session_id: item.id.clone(),
        session: item,
    }))
}

async fn activate_session(
    State(state): State<AppState>,
    Json(req): Json<ActivateSessionRequest>,
) -> ApiResult<Value> {
    let session_id = state
        .agent
        .activate_session(&req.canvas_id, &req.session_id)
        .await?;
    Ok(ok(json!({ "sessionId": session_id })))
}

async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<AgentSessionRow> {
    let item = state.agent.get_session(&id).await?;
    Ok(ok(item))
}

async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteSessionQuery>,
) -> ApiResult<DeleteSessionResult> {
    let result = state
        .agent
        .delete_session(&id, query.canvas_id.as_deref())
        .await?;
    Ok(ok(result))
}

async fn get_history(
    State(state): State<AppState>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<AssistantHistoryView> {
    let history = state
        .agent
        .get_history(query.canvas_id.as_deref(), query.session_id.as_deref())
        .await?;
    Ok(ok(history))
}

async fn chat_stream(
    State(state): State<AppState>,
    Json(req): Json<AssistantChatInput>,
) -> Result<Response, ApiError> {
    let rx = state.agent.start_chat_stream(req).await?;
    let stream = ReceiverStream::new(rx).map(Ok::<String, Infallible>);
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .map_err(AppError::internal)?;
    Ok(resp)
}

async fn cancel_chat(State(state): State<AppState>, body: Bytes) -> ApiResult<Value> {
    let req: CancelChatRequest = if body.is_empty() {
        CancelChatRequest::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let cancel_state = state
        .agent
        .cancel_chat(
            req.canvas_id.as_deref(),
            req.session_id.as_deref(),
            req.request_id.as_deref(),
        )
        .await;
    Ok(ok(json!({ "state": cancel_state })))
}

async fn steer_chat() -> ApiResult<Value> {
    Ok(ok(json!({ "accepted": true })))
}

async fn list_continuations() -> ApiResult<Value> {
    Ok(ok(json!([])))
}

async fn cancel_continuations() -> ApiResult<Value> {
    Ok(ok(json!({ "cancelled": true })))
}

async fn list_generation_orders() -> ApiResult<Value> {
    Ok(ok(json!({ "orders": [] })))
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
        .route("/assistant/ui-session", post(issue_ui_session))
        .route("/assistant/status", get(assistant_status))
        .route("/assistant/host/restart", post(restart_host))
        .route(
            "/assistant/settings",
            get(get_assistant_settings).patch(update_assistant_settings),
        )
        .route("/assistant/tools", get(list_tools))
        .route(
            "/assistant/sessions",
            get(list_sessions).post(create_session),
        )
        .route("/assistant/sessions/activate", post(activate_session))
        .route(
            "/assistant/sessions/{id}",
            get(get_session).delete(delete_session),
        )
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
        .route("/assistant/history", get(get_history))
        .route("/assistant/chat", post(chat_stream))
        .route("/assistant/cancel", post(cancel_chat))
        .route("/assistant/steer", post(steer_chat))
        .route("/assistant/continuations", get(list_continuations))
        .route(
            "/assistant/continuations/cancel",
            post(cancel_continuations),
        )
        .route("/assistant/generation-orders", get(list_generation_orders))
}
