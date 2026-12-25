//! Phase 3 业务域 HTTP 路由：工作流（`/workflows`）、技能（`/skills`）、团队（`/teams`）、审校（`/critiques`）、诊断（`/diagnostics`）。

use crate::{default_empty_json, ok, ApiResult, AppState, DeletedPayload, ListQuery};
use axum::{
    extract::{Path, Query, State},
    routing::{delete, get, post},
    Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{
        ArtCritiqueRow, CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow,
        SkillRow, TeamMemberRow, TeamPointEventRow, TeamRow,
    },
    repo::UpsertSkillInput,
};
use beeftv_domain::{
    diagnostics::{build_diagnostics_report, DiagnosticsReport},
    workflow::WorkflowService,
    ArtCritiqueService, SkillService, TeamService,
};
use serde::{Deserialize, Serialize};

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
struct UpsertSkillRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    author_name: String,
    #[serde(default)]
    version_label: String,
    #[serde(default)]
    source_type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    instruction: String,
    #[serde(default = "default_enabled_status")]
    status: i64,
}

fn default_enabled_status() -> i64 {
    1
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTeamRequest {
    name: String,
    #[serde(default)]
    initial_credits: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddTeamMemberRequest {
    member_name: String,
    #[serde(default)]
    role: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdjustCreditsRequest {
    delta: i64,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreditAdjustPayload {
    team: TeamRow,
    ledger: TeamPointEventRow,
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

async fn list_skills(State(state): State<AppState>) -> ApiResult<Vec<SkillRow>> {
    let items = SkillService::list(&state.db, &state.workspace_id).await?;
    Ok(ok(items))
}

async fn upsert_skill(
    State(state): State<AppState>,
    Json(req): Json<UpsertSkillRequest>,
) -> ApiResult<SkillRow> {
    let item = SkillService::install_or_update(
        &state.db,
        &state.workspace_id,
        UpsertSkillInput {
            name: req.name,
            author_name: req.author_name,
            version_label: req.version_label,
            source_type: req.source_type,
            description: req.description,
            instruction: req.instruction,
            status: req.status,
        },
    )
    .await?;
    Ok(ok(item))
}

async fn delete_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<DeletedPayload> {
    let deleted = SkillService::uninstall(&state.db, &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("技能不存在").into());
    }
    Ok(ok(DeletedPayload { deleted }))
}

async fn list_teams(State(state): State<AppState>) -> ApiResult<Vec<TeamRow>> {
    let items = TeamService::list(&state.db, &state.workspace_id).await?;
    Ok(ok(items))
}

async fn create_team(
    State(state): State<AppState>,
    Json(req): Json<CreateTeamRequest>,
) -> ApiResult<TeamRow> {
    let item =
        TeamService::create(&state.db, &state.workspace_id, req.name, req.initial_credits).await?;
    Ok(ok(item))
}

async fn list_team_members(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
) -> ApiResult<Vec<TeamMemberRow>> {
    let items = TeamService::members(&state.db, &state.workspace_id, &team_id).await?;
    Ok(ok(items))
}

async fn add_team_member(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
    Json(req): Json<AddTeamMemberRequest>,
) -> ApiResult<TeamMemberRow> {
    let item = TeamService::add_member(
        &state.db,
        &state.workspace_id,
        &team_id,
        req.member_name,
        req.role,
    )
    .await?;
    Ok(ok(item))
}

async fn adjust_team_credits(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
    Json(req): Json<AdjustCreditsRequest>,
) -> ApiResult<CreditAdjustPayload> {
    let (team, ledger) = TeamService::adjust_credits(
        &state.db,
        &state.workspace_id,
        &team_id,
        req.delta,
        req.reason,
    )
    .await?;
    Ok(ok(CreditAdjustPayload { team, ledger }))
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
        .route("/skills", get(list_skills).post(upsert_skill))
        .route("/skills/{id}", delete(delete_skill))
        .route("/teams", get(list_teams).post(create_team))
        .route(
            "/teams/{id}/members",
            get(list_team_members).post(add_team_member),
        )
        .route("/teams/{id}/credits", post(adjust_team_credits))
        .route("/critiques", get(list_critiques).post(create_critique))
        .route("/diagnostics", get(get_diagnostics))
}
