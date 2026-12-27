//! Axum HTTP / SSE 接口层：1:1 替代 `backend/internal/handler`。
//!
//! 所有接口挂载在 `/api` 前缀下，响应统一遵循 `{ code, data, msg, reason, details }` 信封。

pub mod access;
mod api_routes;
use api_routes::ApiRoutes;
mod account_credentials;
mod assistant_access;
mod correlation;
mod routes_agent;
mod routes_assistant;
mod routes_assistant_skills;
mod routes_operations;
mod routes_assets;
mod routes_ark_private_assets;
mod routes_creation;
mod routes_ai_relay;
mod routes_canvas_compat;
mod routes_canvas_workflows;
mod routes_chunked_upload;
mod routes_connection;
mod routes_domain;
mod routes_diagnostics;
mod routes_features;
mod routes_user_data;
mod routes_team_art;
mod routes_preferences;
mod routes_skill_market;
mod routes_skills;
mod routes_folders;
mod routes_plugins;
pub mod routes_plugin_center;
mod routes_pricing;
mod routes_projects;
mod routes_project_shots;
mod routes_project_assets;
mod routes_project_workflows;
mod routes_providers;
mod routes_r2_storage;
mod routes_resources;
mod routes_settings_compat;
mod routes_status;
mod routes_task_bind;
mod routes_tasks;
mod routes_timeline;
mod routes_media_upscale;
mod routes_team_canvas;
mod routes_team_ai;
mod routes_team_projects;
mod routes_team_workflows;
mod team_generation;
mod routes_team_collab;
mod routes_team_media;
mod routes_team_workspace;
mod routes_workspace;
mod workflow_executor;
pub mod security;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use beeftv_agent::AgentRuntime;
use beeftv_core::{ApiEnvelope, AppError};
use beeftv_db::{
    models::{CanvasProjectRow, WorkspaceRow},
    repo,
    Database, DbError, migration::MigrationReport,
};
use beeftv_media::storage::LocalResourceStore;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::TaskWorkerHandle};
use serde::{Deserialize, Serialize};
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
            DbError::UploadQuota(msg) => ApiError(AppError::forbidden(msg)
                .with_code(40301)
                .with_reason(beeftv_core::ErrorReason::Custom("quota_exceeded".into()))),
            DbError::CanvasTooLarge(_) => ApiError(AppError::new(413, err.to_string())
                .with_reason(beeftv_core::ErrorReason::Custom("canvas_document_too_large".into()))),
            DbError::RevisionConflict { expected, actual } => ApiError(AppError::conflict(format!(
                "内容版本已更新（期望 {expected}，当前 {actual}），请刷新后重试"
            ))),
            DbError::NotFound(msg) => ApiError(AppError::not_found(msg)),
            DbError::Conflict(msg) => ApiError(AppError::conflict(msg)),
            DbError::Invalid(msg) => ApiError(AppError::bad_request(msg)),
            DbError::Forbidden(msg) => ApiError(AppError::forbidden(msg)),
            DbError::ConversationDeleted => ApiError(AppError::conflict(err.to_string())
                .with_reason(beeftv_core::ErrorReason::Custom("conversation_deleted".into()))),
            DbError::MessageTaskMismatch => ApiError(AppError::conflict(err.to_string())
                .with_reason(beeftv_core::ErrorReason::Custom("message_task_mismatch".into()))),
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
struct SystemStatusPayload {
    runtime: &'static str,
    workspace_id: String,
    schema: MigrationReport,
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

#[derive(Serialize)]
pub(crate) struct DeletedPayload {
    pub deleted: bool,
}

pub(crate) fn default_empty_json() -> String {
    "{}".to_string()
}

async fn system_status(State(state): State<AppState>) -> ApiResult<SystemStatusPayload> {
    let schema = state.db.migration_report().await?;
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
            Method::HEAD,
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
            header::HeaderName::from_static("traceparent"),
            header::HeaderName::from_static("x-canvas-trace-id"),
            header::HeaderName::from_static("x-canvas-upstream-url"),
            header::HeaderName::from_static("x-canvas-upstream-format"),
            header::HeaderName::from_static("x-canvas-upstream-base-url"),
            header::HeaderName::from_static("x-canvas-upstream-headers"),
            header::HeaderName::from_static("x-idempotency-key"),
            header::HeaderName::from_static("x-beeftv-session"),
            header::HeaderName::from_static("x-beeftv-ui-session"),
            header::HeaderName::from_static("x-dxtv-account"),
            header::HeaderName::from_static("x-dxtv-personal-account"),
        ])
        .expose_headers([
            header::CONTENT_DISPOSITION,
            header::HeaderName::from_static("x-request-id"),
            header::HeaderName::from_static("x-canvas-trace-id"),
            header::HeaderName::from_static("x-diagnostic-bundle-id"),
            header::HeaderName::from_static("x-diagnostic-schema-version"),
        ])
        .allow_credentials(true)
}

/// 启动任何恢复任务之前，先确定主工作区的插件归属和可执行协议。
pub async fn load_plugin_registry(
    db: &Database,
    workspace_id: &str,
    require_auth: bool,
    directory: &std::path::Path,
) -> Result<PluginRegistry, AppError> {
    let registry = PluginRegistry::with_builtins();
    let owner = if require_auth {
        repo::first_team_user_id(db.pool()).await.map_err(AppError::internal)?
    } else {
        Some(workspace_id.to_owned())
    };
    if let Some(id) = owner {
        registry.bind_primary_once(&id);
    }
    routes_plugin_center::bootstrap(db, &registry, directory).await?;
    Ok(registry)
}

pub async fn build_application(state: AppState) -> Result<Router, AppError> {
    routes_skills::seed(&state).await?;
    Ok(build_router(state))
}

pub fn build_router(state: AppState) -> Router {
    let api_routes = ApiRoutes::new()
        .merge(routes_status::routes())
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
        .merge(routes_assets::routes())
        .merge(routes_ark_private_assets::routes())
        .merge(routes_creation::routes())
        .merge(routes_tasks::routes())
        .merge(routes_timeline::routes())
        .merge(routes_media_upscale::routes())
        .merge(routes_projects::routes())
        .merge(routes_project_shots::routes())
        .merge(routes_project_assets::routes())
        .merge(routes_project_workflows::routes())
        .merge(routes_resources::routes())
        .merge(routes_chunked_upload::routes())
        .merge(routes_ai_relay::routes())
        .merge(routes_providers::routes())
        .merge(routes_r2_storage::routes())
        .merge(routes_plugins::routes())
        .merge(routes_plugin_center::routes())
        .merge(routes_domain::routes())
        .merge(routes_diagnostics::routes())
        .merge(routes_features::routes())
        .merge(routes_user_data::routes())
        .merge(routes_team_art::routes())
        .merge(routes_preferences::routes())
        .merge(routes_skill_market::routes())
        .merge(routes_skills::routes())
        .merge(routes_connection::routes())
        .merge(routes_pricing::routes())
        .merge(routes_agent::routes())
        .merge(routes_assistant::routes())
        .merge(routes_assistant_skills::routes())
        .merge(routes_operations::routes())
        .merge(routes_workspace::routes())
        .merge(routes_canvas_compat::routes())
        .merge(routes_canvas_workflows::routes())
        .merge(routes_folders::routes())
        .merge(routes_settings_compat::routes())
        .merge(routes_team_collab::routes())
        .merge(routes_team_canvas::routes())
        .merge(routes_team_ai::routes())
        .merge(routes_team_projects::routes())
        .merge(routes_team_workflows::routes())
        .merge(team_generation::routes())
        .merge(routes_team_media::routes())
        .merge(routes_team_workspace::routes());

    let (api_routes, _) = api_routes.finish(&state);
    let gateway = access::WorkspaceGateway::new(state, api_routes);

    Router::new()
        .nest_service("/api", tower::service_fn(move |req| {
            let gateway = gateway.clone();
            async move { gateway.dispatch(req).await }
        }))
        .layer(build_cors_layer())
        .layer(TraceLayer::new_for_http().make_span_with(|req: &axum::extract::Request| {
            tracing::info_span!("api", method = %req.method())
        }))
        .layer(axum::middleware::from_fn(correlation::stamp))
}
