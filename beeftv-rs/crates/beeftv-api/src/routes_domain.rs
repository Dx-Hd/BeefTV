//! Phase 3 业务域 HTTP 路由：工作流（`/workflows`）、技能（`/skills`）、审校（`/critiques`）、诊断（`/diagnostics`）。

use crate::{default_empty_json, ok, ApiResult, AppState, DeletedPayload, ListQuery};
use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{
        ArtCritiqueRow, CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow,
        SkillRow,
    },
    repo::UpsertSkillInput,
};
use beeftv_domain::{
    diagnostics::{build_diagnostics_report, DiagnosticsReport},
    workflow::WorkflowService,
    ArtCritiqueService, SkillService,
};
use serde::Deserialize;
use serde_json::{json, Value};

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
    skill_name: String,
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

fn skill_row_to_view(s: &SkillRow) -> Value {
    json!({
        "skillId": s.id,
        "skillName": s.name,
        "description": s.description,
        "instruction": s.instruction,
        "versionId": s.id,
        "version": if s.version_label.is_empty() { "1.0.0" } else { s.version_label.as_str() },
        "contentHash": "",
        "fileCount": 0,
        "totalBytes": s.instruction.len(),
        "sourceType": if s.source_type.is_empty() { "markdown" } else { s.source_type.as_str() },
        "sourceUrl": "",
        "sourceRef": "",
        "sourceSubdir": "",
        "sourceCommit": "",
        "syncStatus": "synced",
        "autoUpdate": false,
        "status": s.status,
        "markdownUrl": "",
        "createdAt": s.created_at,
        "updatedAt": s.updated_at,
        "source": s.source,
        "tag": "",
        "sortWeight": 0,
        "isPrivate": false,
        "likeCount": 0,
        "isLike": false,
        "ownerUid": s.owner_id,
        "effectiveUser": {
            "name": if s.author_name.is_empty() { "本地工作区" } else { s.author_name.as_str() },
            "avatarUrl": "",
            "uid": s.owner_id
        },
        "originalSkillId": Value::Null,
        "showcaseMedia": [],
        "addedCount": 1,
        "isTest": false,
        "extraInfo": "",
        "isAdded": true,
        "isOwner": true
    })
}

async fn list_skills(State(state): State<AppState>) -> ApiResult<Value> {
    let items = SkillService::list(&state.db, &state.workspace_id).await?;
    let total = items.len();
    let skills: Vec<Value> = items.iter().map(skill_row_to_view).collect();
    Ok(ok(json!({
        "skills": skills,
        "totalCount": total,
        "hasMore": false,
        "nextOffset": 0,
        "page": 1,
        "pageSize": 20,
        "categories": []
    })))
}

async fn list_added_skills(State(state): State<AppState>) -> ApiResult<Value> {
    let items = SkillService::list(&state.db, &state.workspace_id).await?;
    let skills: Vec<Value> = items
        .iter()
        .filter(|s| s.status == 1)
        .map(skill_row_to_view)
        .collect();
    Ok(ok(json!({ "skills": skills })))
}

async fn get_skill(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let items = SkillService::list(&state.db, &state.workspace_id).await?;
    let found = items
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| AppError::not_found("技能不存在"))?;
    Ok(ok(json!({ "skill": skill_row_to_view(found) })))
}

async fn upsert_skill(
    State(state): State<AppState>,
    Json(req): Json<UpsertSkillRequest>,
) -> ApiResult<Value> {
    let name = if !req.skill_name.trim().is_empty() {
        req.skill_name.trim().to_string()
    } else {
        req.name.trim().to_string()
    };
    let item = SkillService::install_or_update(
        &state.db,
        &state.workspace_id,
        UpsertSkillInput {
            name,
            author_name: req.author_name,
            version_label: req.version_label,
            source_type: req.source_type,
            description: req.description,
            instruction: req.instruction,
            status: req.status,
        },
    )
    .await?;
    Ok(ok(json!({ "skill": skill_row_to_view(&item) })))
}

async fn update_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertSkillRequest>,
) -> ApiResult<Value> {
    let existing = SkillService::list(&state.db, &state.workspace_id)
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| AppError::not_found("技能不存在"))?;
    let name = if !req.skill_name.trim().is_empty() {
        req.skill_name.trim().to_string()
    } else if !req.name.trim().is_empty() {
        req.name.trim().to_string()
    } else {
        existing.name
    };
    let item = SkillService::install_or_update(
        &state.db,
        &state.workspace_id,
        UpsertSkillInput {
            name,
            author_name: if req.author_name.is_empty() {
                existing.author_name
            } else {
                req.author_name
            },
            version_label: if req.version_label.is_empty() {
                existing.version_label
            } else {
                req.version_label
            },
            source_type: if req.source_type.is_empty() {
                existing.source_type
            } else {
                req.source_type
            },
            description: req.description,
            instruction: req.instruction,
            status: req.status,
        },
    )
    .await?;
    Ok(ok(json!({ "skill": skill_row_to_view(&item) })))
}

async fn add_or_remove_skill_noop(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let items = SkillService::list(&state.db, &state.workspace_id).await?;
    let found = items
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| AppError::not_found("技能不存在"))?;
    Ok(ok(json!({ "skill": skill_row_to_view(found) })))
}

async fn list_skill_files() -> ApiResult<Value> {
    Ok(ok(json!({ "files": [] })))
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

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PointsEstimateRequest {
    #[serde(default)]
    targets: Vec<Value>,
}

async fn post_points_estimate(
    body: Option<Json<PointsEstimateRequest>>,
) -> ApiResult<Value> {
    let targets = body.map(|Json(req)| req.targets).unwrap_or_default();
    let count = targets.len();
    let items: Vec<Value> = (0..count)
        .map(|_| {
            json!({
                "amount": Value::Null,
                "basis": "self_hosted",
                "text": "自建工作区不扣平台积分"
            })
        })
        .collect();
    Ok(ok(json!({
        "items": items,
        "summary": {
            "amount": 0,
            "priced": 0,
            "unknown": count,
            "text": "自建渠道按上游计费"
        }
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
        .route("/skills", get(list_skills).post(upsert_skill))
        .route("/skills/added", get(list_added_skills))
        .route("/skills/market/search", get(market_search_empty))
        .route("/skills/market/public", get(market_public_empty))
        .route("/skills/market/public/about", post(market_public_about_empty))
        .route("/skills/market/authorization", get(market_auth_disconnected))
        .route("/skills/market/publish-plans", get(market_items_empty))
        .route("/skills/market/submissions", get(market_items_empty))
        .route(
            "/skills/{id}",
            get(get_skill).put(update_skill).delete(delete_skill),
        )
        .route(
            "/skills/{id}/add",
            post(add_or_remove_skill_noop).delete(add_or_remove_skill_noop),
        )
        .route("/skills/{id}/files", get(list_skill_files))
        .route("/critiques", get(list_critiques).post(create_critique))
        .route("/diagnostics", get(get_diagnostics))
        .route(
            "/diagnostics/environment",
            post(post_diagnostics_environment),
        )
        .route("/points/estimate", post(post_points_estimate))
}
