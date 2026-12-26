//! 个人项目制作步骤、原任务产物登记与画布制作上下文。
use crate::{ApiError, ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{get, patch, post},
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::repo_project_workflows::{self as flow, ProductionError};
use serde_json::{Value, json};
use std::collections::HashMap;

/// 画布原单登记后仍使用其原始输入和重试摘要，只在项目回读视图补充镜头归属。
pub(crate) fn enrich_task_context(detail: &mut Value) {
    let mut stages = HashMap::new();
    for flow in detail["workflows"].as_array().into_iter().flatten() {
        let Some(unit) = flow["instance"]["unitId"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        for step in flow["steps"].as_array().into_iter().flatten() {
            if let (Some(key), Some(id)) = (step["stepKey"].as_str(), step["id"].as_str()) {
                stages.insert((unit, key), id);
            }
        }
    }
    let mut attached = HashMap::new();
    for artifact in detail["shotArtifacts"].as_array().into_iter().flatten() {
        let Some(id) = artifact["taskId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(kind) = artifact["type"].as_str() else {
            continue;
        };
        let key = if kind == "action_board" { "previz" } else { kind };
        let unit = artifact["unitId"].as_str().unwrap_or_default();
        let mut context = json!({"domainProjectId":artifact["projectId"],"shotId":artifact["shotId"],"artifactType":kind});
        if let Some(step) = stages.get(&(unit, key)) {
            context["workflowStepId"] = json!(step)
        }
        attached.insert(id.to_owned(), context);
    }
    for task in detail["tasks"].as_array_mut().into_iter().flatten() {
        let bound = task["id"].as_str().and_then(|id| attached.remove(id));
        let raw = task["inputJson"]
            .as_str()
            .filter(|s| s.contains("workflowStepId"))
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_default();
        for field in ["domainProjectId", "shotId", "workflowStepId", "artifactType"] {
            if let Some(value) = bound
                .as_ref()
                .and_then(|v| v[field].as_str())
                .or_else(|| raw[field].as_str())
                .filter(|s| !s.is_empty())
            {
                task["clientContext"][field] = json!(value);
            }
        }
    }
}

impl From<ProductionError> for ApiError {
    fn from(err: ProductionError) -> Self {
        match err {
            ProductionError::Storage(db) => db.into(),
            ProductionError::Conflict(reason, message) => AppError::conflict(message)
                .with_reason(ErrorReason::Custom(reason.to_owned()))
                .into(),
        }
    }
}

fn fields(body: &Value, allowed: &[&str]) -> Result<(), AppError> {
    if !body.as_object().is_some_and(|map| {
        map.iter()
            .all(|(k, v)| allowed.contains(&k.as_str()) && v.is_string())
    }) {
        return Err(AppError::bad_request("制作记录参数无效"));
    }
    Ok(())
}
async fn create(
    State(s): State<AppState>,
    Path(project): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    fields(&body, &["unitId"])?;
    let workflow = flow::create(
        s.db.pool(),
        &s.workspace_id,
        &project,
        body["unitId"].as_str().unwrap_or_default().trim(),
    )
    .await?;
    Ok(ok(json!({"workflow":workflow})))
}
async fn update(
    State(s): State<AppState>,
    Path((project, key)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    fields(&body, &["status", "outputJson", "error"])?;
    let step = flow::update_step(s.db.pool(), &s.workspace_id, &project, &key, &body).await?;
    Ok(ok(json!({"step":step})))
}
async fn register(
    State(s): State<AppState>,
    Path((project, key)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    fields(
        &body,
        &[
            "taskId",
            "canvasId",
            "unitId",
            "shotId",
            "shotRevisionId",
            "artifactType",
            "assetVersionId",
            "resourceId",
            "mediaType",
            "role",
            "metadataJson",
            "outputJson",
        ],
    )?;
    let step = flow::register_output(s.db.pool(), &s.workspace_id, &project, &key, &body).await?;
    Ok(ok(json!({"step":step})))
}
async fn read_context(
    State(s): State<AppState>,
    Path((project, canvas)): Path<(String, String)>,
    Query(q): Query<Value>,
) -> ApiResult<Value> {
    let context = flow::context(s.db.pool(), &s.workspace_id, &project, &canvas, &q).await?;
    Ok(ok(json!({"context":context})))
}
async fn attach(
    State(s): State<AppState>,
    Path((project, canvas)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    fields(
        &body,
        &[
            "unitId",
            "shotId",
            "shotRevisionId",
            "stepKey",
            "taskId",
            "resourceId",
        ],
    )?;
    Ok(ok(flow::register_canvas(
        s.db.pool(),
        &s.workspace_id,
        &project,
        &canvas,
        &body,
    )
    .await?))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/projects/{id}/workflows",
            post(create).layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route("/projects/{id}/workflow-steps/{step_id}", patch(update))
        .route(
            "/projects/{id}/workflow-steps/{step_id}/task-output",
            post(register),
        )
        .layer(DefaultBodyLimit::max(256 << 10))
        .route(
            "/projects/{id}/canvases/{canvas_id}/production-context",
            get(read_context)
                .post(attach)
                .layer(DefaultBodyLimit::max(16 << 10)),
        )
}
