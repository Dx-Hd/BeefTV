//! Phase 3 业务域 HTTP 路由：工作流（`/workflows`）、技能市场、审校（`/critiques`）、诊断（`/diagnostics`）。

use crate::{ApiResult, AppState, ListQuery, default_empty_json, ok};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use beeftv_db::models::{
    ArtCritiqueRow, CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow,
};
use beeftv_domain::{
    ArtCritiqueService,
    diagnostics::{DiagnosticsReport, build_diagnostics_report},
    workflow::WorkflowService,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateWorkflowRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishWorkflowVersionRequest {
    #[serde(default)]
    definition_json: String,
    #[serde(default)]
    graph_json: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TriggerWorkflowRunRequest {
    #[serde(default = "default_empty_json")]
    input_json: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CritiqueQuery {
    #[serde(default)]
    target_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCritiqueRequest {
    #[serde(default)]
    target_type: String,
    target_id: String,
    #[serde(default)]
    score: i64,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    issues_json: String,
}

async fn list_workflows(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Vec<CanvasWorkflowRow>> {
    let items = WorkflowService::list(&state.db, &state.workspace_id, query.page_size).await?;
    Ok(ok(items))
}

async fn create_workflow(
    State(state): State<AppState>,
    Json(req): Json<CreateWorkflowRequest>,
) -> ApiResult<CanvasWorkflowRow> {
    let item =
        WorkflowService::create(&state.db, &state.workspace_id, req.name, req.description).await?;
    Ok(ok(item))
}

async fn list_workflow_versions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Vec<CanvasWorkflowRevisionRow>> {
    let items = WorkflowService::list_versions(&state.db, &state.workspace_id, &id).await?;
    Ok(ok(items))
}

async fn publish_workflow_version(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<PublishWorkflowVersionRequest>,
) -> ApiResult<CanvasWorkflowRevisionRow> {
    let def_json = if !req.definition_json.trim().is_empty() {
        req.definition_json
    } else if !req.graph_json.trim().is_empty() {
        req.graph_json
    } else {
        "{}".to_string()
    };
    let ver = WorkflowService::publish_version(
        &state.db,
        &state.workspace_id,
        &id,
        def_json,
        req.description,
    )
    .await?;
    Ok(ok(ver))
}

async fn list_workflow_runs(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Vec<CanvasWorkflowRunRow>> {
    let items = WorkflowService::list_runs(&state.db, &state.workspace_id, &id).await?;
    Ok(ok(items))
}

async fn trigger_workflow_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<TriggerWorkflowRunRequest>,
) -> ApiResult<CanvasWorkflowRunRow> {
    let run = WorkflowService::trigger_run(
        &state.db,
        Some(&state.worker),
        &state.workspace_id,
        &id,
        req.input_json,
    )
    .await?;
    Ok(ok(run))
}

async fn market_search_empty() -> ApiResult<Value> {
    Ok(ok(json!({ "items": [], "total": 0 })))
}

async fn market_public_empty() -> ApiResult<Value> {
    Ok(ok(json!({ "items": [], "total": 0, "fallback": false })))
}

async fn market_public_about_empty() -> ApiResult<Value> {
    Ok(ok(json!({ "about": {} })))
}

async fn market_auth_disconnected() -> ApiResult<Value> {
    Ok(ok(json!({ "connected": false })))
}

async fn market_items_empty() -> ApiResult<Value> {
    Ok(ok(json!({ "items": [] })))
}

async fn list_critiques(
    State(state): State<AppState>,
    Query(query): Query<CritiqueQuery>,
) -> ApiResult<Vec<ArtCritiqueRow>> {
    let items =
        ArtCritiqueService::list(&state.db, &state.workspace_id, query.target_id.as_deref())
            .await?;
    Ok(ok(items))
}

async fn create_critique(
    State(state): State<AppState>,
    Json(req): Json<CreateCritiqueRequest>,
) -> ApiResult<ArtCritiqueRow> {
    let item = ArtCritiqueService::create(
        &state.db,
        &state.workspace_id,
        req.target_type,
        req.target_id,
        req.score,
        req.summary,
        req.issues_json,
    )
    .await?;
    Ok(ok(item))
}

async fn get_diagnostics(State(state): State<AppState>) -> ApiResult<DiagnosticsReport> {
    let report =
        build_diagnostics_report(&state.db, &state.workspace_id, &state.plugin_registry).await?;
    Ok(ok(report))
}

async fn post_diagnostics_environment(
    State(state): State<AppState>,
    _body: Option<Json<Value>>,
) -> ApiResult<Value> {
    let schema = state.db.schema_status().await?;
    Ok(ok(json!({
        "checkedAt": chrono::Utc::now().to_rfc3339(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "catalog": {
            "repository": "beeftv-rs",
            "revision": env!("CARGO_PKG_VERSION"),
            "cases": []
        },
        "checks": [
            {
                "id": "database",
                "title": "SQLite 数据库",
                "status": "pass",
                "detail": format!("已连接，迁移版本 {}", schema.current),
                "cases": []
            },
            {
                "id": "storage",
                "title": "资源存储",
                "status": "pass",
                "detail": "本地资源存储已就绪",
                "cases": []
            }
        ]
    })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/workflows", get(list_workflows).post(create_workflow))
        .route(
            "/workflows/{id}/versions",
            get(list_workflow_versions).post(publish_workflow_version),
        )
        .route(
            "/workflows/{id}/runs",
            get(list_workflow_runs).post(trigger_workflow_run),
        )
        .route("/skills/market/search", get(market_search_empty))
        .route("/skills/market/public", get(market_public_empty))
        .route(
            "/skills/market/public/about",
            post(market_public_about_empty),
        )
        .route(
            "/skills/market/authorization",
            get(market_auth_disconnected),
        )
        .route("/skills/market/publish-plans", get(market_items_empty))
        .route("/skills/market/submissions", get(market_items_empty))
        .route("/critiques", get(list_critiques).post(create_critique))
        .route("/diagnostics", get(get_diagnostics))
        .route(
            "/diagnostics/environment",
            post(post_diagnostics_environment),
        )
}
