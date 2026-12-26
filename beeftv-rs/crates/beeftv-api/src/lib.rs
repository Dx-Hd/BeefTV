//! Axum HTTP / SSE 接口层：1:1 替代 `backend/internal/handler`。
//!
//! 所有接口挂载在 `/api` 前缀下，响应统一遵循 `{ code, data, msg, reason, details }` 信封。

mod routes_agent;
mod routes_ai_relay;
mod routes_canvas_compat;
mod routes_canvas_workflows;
mod routes_chunked_upload;
mod routes_domain;
mod routes_folders;
mod routes_plugins;
mod routes_projects;
mod routes_providers;
mod routes_r2_storage;
mod routes_resources;
mod routes_settings_compat;
mod routes_task_bind;
mod routes_team_canvas;
mod routes_team_collab;
mod routes_team_media;
mod routes_team_workspace;
mod routes_workspace;
mod workflow_executor;
pub mod security;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, patch, post},
    Json, Router,
};
use beeftv_agent::AgentRuntime;
use beeftv_core::{ApiEnvelope, AppError};
use beeftv_db::{
    models::{AssetRow, CanvasProjectRow, TaskRow, WorkspaceRow},
    repo::{self, CreateTaskBindingInput, CreateTaskInput},
    Database, DbError, SchemaStatus,
};
use beeftv_media::storage::LocalResourceStore;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::{TextEvent, TextReplayHub},
    worker::TaskWorkerHandle,
};
use futures::stream::Stream;
use routes_plugins::CreateTaskBindingSpec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt as _;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub workspace_id: String,
    pub text_replay: TextReplayHub,
    pub storage: LocalResourceStore,
    pub plugin_registry: PluginRegistry,
    pub worker: TaskWorkerHandle,
    pub agent: AgentRuntime,
    pub security: security::SecurityConfig,
    pub rate_limiter: security::RateLimiter,
}

pub fn ok<T: Serialize>(data: T) -> Json<ApiEnvelope<T>> {
    Json(ApiEnvelope::ok(data))
}

pub struct ApiError(pub AppError);

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        Self(err)
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::RevisionConflict { expected, actual } => ApiError(AppError::conflict(format!(
                "内容版本已更新（期望 {expected}，当前 {actual}），请刷新后重试"
            ))),
            DbError::NotFound(msg) => ApiError(AppError::not_found(msg)),
            DbError::Conflict(msg) => ApiError(AppError::conflict(msg)),
            other => ApiError(AppError::internal(other)),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        if status.is_server_error() {
            tracing::error!(status = status.as_u16(), reason = ?self.0.reason, "api handler failed");
        }
        (status, Json(self.0.to_envelope())).into_response()
    }
}

pub type ApiResult<T> = Result<Json<ApiEnvelope<T>>, ApiError>;

#[derive(Serialize)]
struct HealthPayload {
    status: &'static str,
    runtime: &'static str,
}

#[derive(Serialize)]
struct SystemStatusPayload {
    runtime: &'static str,
    workspace_id: String,
    schema: SchemaStatus,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListQuery {
    #[serde(default = "default_page_size")]
    pub page_size: i64,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub active_only: Option<bool>,
}

fn default_page_size() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCanvasRequest {
    id: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default = "default_empty_json")]
    payload_json: String,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    library_folder_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCanvasRequest {
    title: Option<String>,
    payload_json: Option<String>,
    expected_revision: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAssetRequest {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    title: String,
    #[serde(default = "default_empty_json")]
    payload_json: String,
    #[serde(default)]
    folder_id: String,
}

#[derive(Serialize)]
pub(crate) struct DeletedPayload {
    pub deleted: bool,
}

pub(crate) fn default_empty_json() -> String {
    "{}".to_string()
}

async fn health() -> ApiResult<HealthPayload> {
    Ok(ok(HealthPayload {
        status: "ok",
        runtime: "rust",
    }))
}

async fn system_status(State(state): State<AppState>) -> ApiResult<SystemStatusPayload> {
    let schema = state.db.schema_status().await?;
    Ok(ok(SystemStatusPayload {
        runtime: "rust",
        workspace_id: state.workspace_id,
        schema,
    }))
}

async fn get_workspace(State(state): State<AppState>) -> ApiResult<WorkspaceRow> {
    let ws = repo::ensure_default_workspace(state.db.pool()).await?;
    Ok(ok(ws))
}

async fn list_canvas_projects(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Vec<CanvasProjectRow>> {
    let items =
        repo::list_canvas_projects(state.db.pool(), &state.workspace_id, query.page_size).await?;
    Ok(ok(items))
}

async fn get_canvas_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<CanvasProjectRow> {
    let item = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
    Ok(ok(item))
}

async fn create_canvas_project(
    State(state): State<AppState>,
    Json(req): Json<CreateCanvasRequest>,
) -> ApiResult<CanvasProjectRow> {
    let item = repo::create_canvas_project(
        state.db.pool(),
        &state.workspace_id,
        req.id,
        req.title,
        req.payload_json,
        req.project_id,
        req.library_folder_id,
    )
    .await?;
    Ok(ok(item))
}

async fn update_canvas_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateCanvasRequest>,
) -> ApiResult<CanvasProjectRow> {
    let item = repo::update_canvas_project(
        state.db.pool(),
        &state.workspace_id,
        &id,
        req.title,
        req.payload_json,
        req.expected_revision,
    )
    .await?
    .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
    Ok(ok(item))
}

async fn delete_canvas_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<DeletedPayload> {
    let deleted = repo::delete_canvas_project(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("画布工程不存在").into());
    }
    Ok(ok(DeletedPayload { deleted }))
}

fn asset_row_to_view(row: &AssetRow) -> serde_json::Value {
    let mut obj = serde_json::from_str::<serde_json::Value>(&row.payload_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    obj.insert("id".to_string(), serde_json::json!(row.id));
    obj.insert("userId".to_string(), serde_json::json!(row.user_id));
    obj.insert("kind".to_string(), serde_json::json!(row.kind));
    obj.insert("category".to_string(), serde_json::json!(row.category));
    obj.insert("status".to_string(), serde_json::json!(row.status));
    obj.insert("title".to_string(), serde_json::json!(row.title));
    if !row.folder_id.is_empty() {
        obj.insert("folderId".to_string(), serde_json::json!(row.folder_id));
    }
    if !row.primary_version_id.is_empty() {
        obj.insert(
            "primaryVersionId".to_string(),
            serde_json::json!(row.primary_version_id),
        );
    }
    obj.insert("createdAt".to_string(), serde_json::json!(row.created_at));
    obj.insert("updatedAt".to_string(), serde_json::json!(row.updated_at));
    serde_json::Value::Object(obj)
}

#[derive(Debug, Deserialize)]
struct BatchAssetIdsRequest {
    #[serde(default)]
    ids: Vec<String>,
}

async fn list_assets(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<serde_json::Value> {
    let page_size = query.page_size.clamp(1, 200);
    let items = repo::list_assets(state.db.pool(), &state.workspace_id, page_size).await?;
    let mut kind_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut category_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut folder_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut assets = Vec::with_capacity(items.len());
    for row in &items {
        if !row.kind.is_empty() {
            *kind_counts.entry(row.kind.clone()).or_insert(0) += 1;
        }
        if !row.category.is_empty() {
            *category_counts.entry(row.category.clone()).or_insert(0) += 1;
        }
        if !row.folder_id.is_empty() {
            *folder_counts.entry(row.folder_id.clone()).or_insert(0) += 1;
        }
        assets.push(asset_row_to_view(row));
    }
    let total = assets.len();
    Ok(ok(serde_json::json!({
        "assets": assets,
        "kindCounts": kind_counts,
        "categoryCounts": category_counts,
        "folderCounts": folder_counts,
        "favoriteTotal": 0,
        "recentTotal": total,
        "projectCounts": {},
        "generatedTotal": 0,
        "generatedKindCounts": {},
        "page": 1,
        "pageSize": page_size,
        "total": total,
        "hasMore": false
    })))
}

async fn lookup_assets_batch(
    State(state): State<AppState>,
    Json(req): Json<BatchAssetIdsRequest>,
) -> ApiResult<serde_json::Value> {
    let mut assets = Vec::new();
    for id in req.ids.into_iter().take(100) {
        if let Some(row) = repo::get_asset(state.db.pool(), &state.workspace_id, &id).await? {
            assets.push(asset_row_to_view(&row));
        }
    }
    Ok(ok(serde_json::json!({ "assets": assets })))
}

async fn get_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    let item = repo::get_asset(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("素材不存在"))?;
    Ok(ok(serde_json::json!({ "asset": asset_row_to_view(&item) })))
}

async fn put_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> ApiResult<serde_json::Value> {
    let asset_val = body.get("asset").cloned().unwrap_or(body);
    let mut obj = asset_val
        .as_object()
        .cloned()
        .ok_or_else(|| AppError::bad_request("素材数据格式无效"))?;
    obj.insert("id".to_string(), serde_json::json!(id));
    let kind = obj.get("kind").and_then(serde_json::Value::as_str).unwrap_or("image").to_string();
    let category = obj.get("category").and_then(serde_json::Value::as_str).unwrap_or("other").to_string();
    let status = obj.get("status").and_then(serde_json::Value::as_str).unwrap_or("confirmed").to_string();
    let title = obj.get("title").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
    let folder_id = obj.get("folderId").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
    let primary_version_id = obj.get("primaryVersionId").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
    let payload_json = serde_json::to_string(&serde_json::Value::Object(obj)).map_err(AppError::internal)?;
    let row = repo::upsert_asset(
        state.db.pool(), &state.workspace_id, &id, kind, category, status, title, folder_id, primary_version_id, payload_json,
    ).await?;
    Ok(ok(serde_json::json!({ "asset": asset_row_to_view(&row) })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveAssetsFolderRequest {
    #[serde(default)]
    asset_ids: Vec<String>,
    #[serde(default)]
    folder_id: String,
}

async fn move_assets_folder(
    State(state): State<AppState>,
    Json(req): Json<MoveAssetsFolderRequest>,
) -> ApiResult<serde_json::Value> {
    let moved = repo::move_assets_folder(state.db.pool(), &state.workspace_id, &req.asset_ids, &req.folder_id).await?;
    Ok(ok(serde_json::json!({ "assetIds": moved, "folderId": req.folder_id })))
}

async fn create_asset(
    State(state): State<AppState>,
    Json(req): Json<CreateAssetRequest>,
) -> ApiResult<AssetRow> {
    let item = repo::create_asset(
        state.db.pool(),
        &state.workspace_id,
        req.kind,
        req.category,
        req.title,
        req.payload_json,
        req.folder_id,
    )
    .await?;
    Ok(ok(item))
}

async fn delete_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<DeletedPayload> {
    let _existing = repo::get_asset(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("素材不存在"))?;

    let refs = repo::find_asset_references(state.db.pool(), &state.workspace_id, &id).await?;
    if !refs.is_empty() {
        let mut details = BTreeMap::new();
        details.insert(
            "references".to_string(),
            serde_json::to_value(&refs).unwrap_or_default(),
        );
        return Err(AppError::conflict("素材仍被引用，无法删除")
            .with_details(details)
            .into());
    }

    let deleted = repo::delete_asset(state.db.pool(), &state.workspace_id, &id).await?;
    Ok(ok(DeletedPayload { deleted }))
}

async fn list_tasks(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Vec<TaskRow>> {
    let items = repo::list_tasks(
        state.db.pool(),
        &state.workspace_id,
        query.project_id.as_deref(),
        query.active_only.unwrap_or(false),
        query.page_size,
    )
    .await?;
    Ok(ok(items))
}

async fn get_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<TaskRow> {
    let item = repo::get_task(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;
    Ok(ok(item))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTaskRequest {
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    client_operation_id: Option<String>,
    #[serde(rename = "type", default)]
    task_type: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    operation: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    input: Option<serde_json::Value>,
    #[serde(default)]
    input_json: Option<String>,
    #[serde(default)]
    canvas_project_id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    bindings: Vec<CreateTaskBindingSpec>,
}

#[derive(Debug, Deserialize)]
struct TextEventsQuery {
    #[serde(default)]
    after: Option<u64>,
}

fn encrypt_task_input_secrets(data_dir: &std::path::Path, raw_input: &mut serde_json::Value) -> Result<(), AppError> {
    let Some(cfg) = raw_input
        .get_mut("config")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(());
    };
    if let Some(plain_key) = cfg.remove("apiKey").and_then(|v| v.as_str().map(str::to_string)) {
        let trimmed = plain_key.trim();
        if !trimmed.is_empty() {
            let enc = beeftv_core::crypto::encrypt(data_dir, trimmed).map_err(AppError::internal)?;
            cfg.insert("apiKeyEncrypted".to_string(), serde_json::Value::String(enc));
        }
    }
    if let Some(plain_secret) = cfg.remove("secretKey").and_then(|v| v.as_str().map(str::to_string)) {
        let trimmed = plain_secret.trim();
        if !trimmed.is_empty() {
            let enc =
                beeftv_core::crypto::encrypt(data_dir, trimmed).map_err(AppError::internal)?;
            cfg.insert(
                "secretKeyEncrypted".to_string(),
                serde_json::Value::String(enc),
            );
        }
    }
    Ok(())
}

async fn create_task(
    State(state): State<AppState>,
    Json(req): Json<CreateTaskRequest>,
) -> ApiResult<TaskRow> {
    if matches!(
        req.task_type.as_str(),
        "cloud_agent" | "cloud_agent_step" | "agent_memory_compact"
    ) {
        return Err(AppError::bad_request("旧版内置 Agent 任务类型已停用").into());
    }
    let input_json = if let Some(mut val) = req.input {
        encrypt_task_input_secrets(state.db.data_dir(), &mut val)?;
        serde_json::to_string(&val).map_err(AppError::internal)?
    } else {
        req.input_json.unwrap_or_else(default_empty_json)
    };
    let task = repo::create_task(
        state.db.pool(),
        &state.workspace_id,
        CreateTaskInput {
            project_id: req.project_id,
            client_operation_id: req.client_operation_id,
            task_type: req.task_type,
            prompt: req.prompt,
            operation: req.operation,
            provider: req.provider,
            model: req.model,
            input_json,
        },
    )
    .await?;

    if !req.canvas_project_id.trim().is_empty() && !req.node_id.trim().is_empty() {
        let _ = repo::create_task_binding(
            state.db.pool(),
            &state.workspace_id,
            CreateTaskBindingInput {
                task_id: task.id.clone(),
                canvas_project_id: req.canvas_project_id,
                node_id: req.node_id,
                target_type: "canvas_node".to_string(),
                target_field: "result".to_string(),
            },
        )
        .await?;
    }
    for spec in req.bindings {
        let _ = repo::create_task_binding(
            state.db.pool(),
            &state.workspace_id,
            CreateTaskBindingInput {
                task_id: task.id.clone(),
                canvas_project_id: spec.canvas_project_id,
                node_id: spec.node_id,
                target_type: spec.target_type,
                target_field: spec.target_field,
            },
        )
        .await?;
    }

    state.worker.notify();
    Ok(ok(task))
}

async fn cancel_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<TaskRow> {
    state.worker.cancel(&id).await;
    let task = repo::cancel_task(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;
    Ok(ok(task))
}

/// 文本任务 SSE 游标事件流：`GET /api/tasks/{id}/text-events`
/// 优先命中内存 `TextReplayHub`，进程重启或内存淘汰后自动从 `task_text_delta` 回放。
async fn task_text_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TextEventsQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let task = repo::get_task(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;

    let header_cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let after = query.after.or(header_cursor).unwrap_or(0);

    let (backlog, rx) = match state.text_replay.peek_backlog(&id, after).await {
        Some((ev, rx)) => (ev, rx),
        None => {
            let db_deltas =
                repo::list_task_text_deltas_after(state.db.pool(), &state.workspace_id, &id, after as i64)
                    .await?;
            let mut events: Vec<TextEvent> = db_deltas
                .into_iter()
                .map(|d| TextEvent {
                    id: d.sequence as u64,
                    event: "delta".to_string(),
                    data: d.content,
                })
                .collect();
            let active = matches!(task.status.as_str(), "queued" | "running" | "text_replay");
            let rx = if active {
                state.text_replay.subscribe(&id, after).await.1
            } else {
                let done_id = events.last().map(|e| e.id + 1).unwrap_or(after + 1);
                events.push(TextEvent {
                    id: done_id,
                    event: "done".to_string(),
                    data: serde_json::json!({ "status": task.status }).to_string(),
                });
                None
            };
            (events, rx)
        }
    };

    let max_backlog_id = backlog.iter().map(|e| e.id).max().unwrap_or(after);
    let initial = futures::stream::iter(backlog.into_iter().map(|ev| {
        Ok(Event::default()
            .id(ev.id.to_string())
            .event(ev.event)
            .data(ev.data))
    }));

    let live = match rx {
        Some(receiver) => futures::future::Either::Left(
            BroadcastStream::new(receiver).filter_map(move |msg| match msg {
                Ok(ev) if ev.id > max_backlog_id => Some(Ok(Event::default()
                    .id(ev.id.to_string())
                    .event(ev.event)
                    .data(ev.data))),
                _ => None,
            }),
        ),
        None => futures::future::Either::Right(futures::stream::empty()),
    };

    Ok(Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    ))
}

fn is_loopback_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    for prefix in [
        "http://127.0.0.1",
        "http://localhost",
        "http://[::1]",
        "https://127.0.0.1",
        "https://localhost",
    ] {
        if lower == prefix || lower.starts_with(&format!("{prefix}:")) {
            return true;
        }
    }
    false
}

fn build_cors_layer() -> CorsLayer {
    let configured: Vec<String> = std::env::var("CANVAS_CORS_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "*")
        .collect();

    let allow_origin = if configured.is_empty() {
        AllowOrigin::predicate(|origin: &HeaderValue, _| {
            origin.to_str().map(is_loopback_origin).unwrap_or(false)
        })
    } else {
        AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .map(|o| configured.iter().any(|c| c.eq_ignore_ascii_case(o)))
                .unwrap_or(false)
        })
    };

    CorsLayer::new()
        .allow_origin(allow_origin)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::RANGE,
            header::ACCEPT,
            header::HeaderName::from_static("last-event-id"),
            header::HeaderName::from_static("x-canvas-upstream-url"),
            header::HeaderName::from_static("x-canvas-upstream-format"),
            header::HeaderName::from_static("x-canvas-upstream-base-url"),
            header::HeaderName::from_static("x-canvas-upstream-headers"),
            header::HeaderName::from_static("x-idempotency-key"),
            header::HeaderName::from_static("x-beeftv-session"),
            header::HeaderName::from_static("x-dxtv-account"),
        ])
        .allow_credentials(true)
}

pub fn build_router(state: AppState) -> Router {
    let api_routes = Router::new()
        .route("/health", get(health))
        .route("/system/status", get(system_status))
        .route("/workspace", get(get_workspace))
        .route(
            "/canvas/projects",
            get(list_canvas_projects).post(create_canvas_project),
        )
        .route(
            "/canvas/projects/{id}",
            get(get_canvas_project)
                .put(update_canvas_project)
                .delete(delete_canvas_project),
        )
        .route("/assets", get(list_assets).post(create_asset))
        .route("/assets/batch", post(lookup_assets_batch))
        .route("/assets/folder", patch(move_assets_folder))
        .route("/assets/{id}", get(get_asset).put(put_asset).delete(delete_asset))
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/{id}", get(get_task))
        .route("/tasks/{id}/cancel", post(cancel_task))
        .route("/tasks/{id}/text-events", get(task_text_events))
        .merge(routes_projects::routes())
        .merge(routes_resources::routes())
        .merge(routes_chunked_upload::routes())
        .merge(routes_ai_relay::routes())
        .merge(routes_providers::routes())
        .merge(routes_r2_storage::routes())
        .merge(routes_plugins::routes())
        .merge(routes_domain::routes())
        .merge(routes_agent::routes())
        .merge(routes_workspace::routes())
        .merge(routes_canvas_compat::routes())
        .merge(routes_canvas_workflows::routes())
        .merge(routes_folders::routes())
        .merge(routes_settings_compat::routes())
        .merge(routes_team_collab::routes())
        .merge(routes_team_canvas::routes())
        .merge(routes_team_media::routes())
        .merge(routes_team_workspace::routes())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            security::require_team_auth_middleware,
        ));

    Router::new()
        .nest("/api", api_routes)
        .with_state(state)
        .layer(build_cors_layer())
        .layer(TraceLayer::new_for_http())
}
