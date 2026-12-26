//! Phase 3 业务域 HTTP 路由：工作流（`/workflows`）、审校（`/critiques`）。

use crate::{ApiResult, AppState, ListQuery, default_empty_json, ok};
use axum::{
    Json,
    extract::{Path, Query, State},
    routing::get,
};
use beeftv_db::models::{
    ArtCritiqueRow, CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow,
};
use beeftv_domain::{ArtCritiqueService, workflow::WorkflowService};
use serde::Deserialize;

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

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/workflows", get(list_workflows).post(create_workflow))
        .route(
            "/workflows/{id}/versions",
            get(list_workflow_versions).post(publish_workflow_version),
        )
        .route(
            "/workflows/{id}/runs",
            get(list_workflow_runs).post(trigger_workflow_run),
        )
        .route("/critiques", get(list_critiques).post(create_critique))
}
