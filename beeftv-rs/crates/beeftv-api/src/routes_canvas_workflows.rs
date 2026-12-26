//! 画布工作流兼容接口（1:1 对齐前端 `web/src/services/api/canvas-workflows.ts`）：
//! - `GET /api/canvas-workflow-operations`
//! - `GET/POST /api/canvas-workflows`
//! - `POST /api/canvas-workflows/validate`
//! - `GET/PUT/DELETE /api/canvas-workflows/{id}`
//! - `GET /api/canvas-workflows/{id}/editor`
//! - `GET/POST /api/canvas-workflows/{id}/runs`
//! - `GET /api/canvas-workflow-runs/{id}`
//! - `POST /api/canvas-workflow-runs/{id}/retry`
//! - `POST /api/canvas-workflow-runs/{id}/cancel`
//! - `POST /api/canvas-workflow-runs/{id}/select-image`

use crate::{ok, routes_team_workspace::team_scope, ApiError, ApiResult, AppState};
use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::{request::Parts, Method},
    routing::{get, post},
    Extension, Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow},
    repo,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
#[path = "workflow_definition.rs"]
pub(crate) mod definition;
use definition::{
    core_operations, input_values, normalize_definition, parse_stored_definition, validate_metadata,
};

#[derive(Clone)]
struct TeamTemplate;

struct TemplateState(AppState);

impl FromRequestParts<AppState> for TemplateState {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if parts.extensions.get::<TeamTemplate>().is_some() {
            let write = !matches!(parts.method, Method::GET | Method::HEAD);
            return Ok(Self(team_scope(state, &parts.headers, write).await?));
        }
        Ok(Self(state.clone()))
    }
}

async fn verified_definition(state: &AppState, raw: Value) -> Result<Value, ApiError> {
    let definition = normalize_definition(raw)?;
    input_values(state, &definition, None).await?;
    Ok(definition)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCanvasWorkflowRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    definition: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCanvasWorkflowRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    definition: Value,
    #[serde(default)]
    expected_revision: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidateCanvasWorkflowRequest {
    #[serde(default)]
    definition: Value,
    #[serde(default)]
    template_id: Option<String>,
    #[serde(default)]
    template_revision: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorQuery {
    #[serde(default)]
    revision: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartWorkflowRunRequest {
    #[serde(default)]
    client_operation_id: String,
    #[serde(default)]
    template_revision: Option<i64>,
    #[serde(default)]
    inputs: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectWorkflowImageRequest {
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    resource_id: String,
}

fn workflow_row_to_dto(row: &CanvasWorkflowRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "description": row.description,
        "definition": parse_stored_definition(&row.definition_json),
        "revision": row.revision.max(1),
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
    })
}

fn revision_row_to_dto(wf: &CanvasWorkflowRow, rev: &CanvasWorkflowRevisionRow) -> Value {
    json!({
        "id": wf.id,
        "name": rev.name,
        "description": rev.description,
        "definition": parse_stored_definition(&rev.definition_json),
        "revision": rev.revision.max(1),
        "createdAt": wf.created_at,
        "updatedAt": wf.updated_at,
    })
}

fn build_initial_run_state(definition: &Value, inputs: Value) -> Value {
    let mut steps = Vec::new();
    if let Some(nodes) = definition.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            let role = node.get("role").and_then(Value::as_str).unwrap_or("");
            if matches!(role, "operation" | "generation" | "depth") {
                let node_id = node.get("id").and_then(Value::as_str).unwrap_or("");
                let title = node.get("title").and_then(Value::as_str).unwrap_or("");
                if !node_id.is_empty() {
                    steps.push(json!({
                        "nodeId": node_id,
                        "title": title,
                        "status": "pending",
                    }));
                }
            }
        }
    }
    json!({
        "steps": steps,
        "outputs": [],
        "inputs": inputs,
    })
}

pub(crate) fn parse_run_state(state_json: &str) -> Map<String, Value> {
    let parsed: Value = serde_json::from_str(state_json).unwrap_or_else(|_| json!({}));
    let mut map = match parsed {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if !matches!(map.get("steps"), Some(Value::Array(_))) {
        map.insert("steps".to_string(), json!([]));
    }
    if !matches!(map.get("outputs"), Some(Value::Array(_))) {
        map.insert("outputs".to_string(), json!([]));
    }
    map
}

fn run_row_to_dto(row: &CanvasWorkflowRunRow) -> Value {
    let state = parse_run_state(&row.state_json);
    let mut obj = Map::new();
    obj.insert("id".to_string(), json!(row.id));
    obj.insert("templateId".to_string(), json!(row.template_id));
    obj.insert("templateName".to_string(), json!(row.template_name));
    obj.insert(
        "templateRevision".to_string(),
        json!(row.template_revision.max(1)),
    );
    obj.insert("status".to_string(), json!(row.status));
    if let Some(err) = state.get("error").and_then(Value::as_str)
        && !err.is_empty()
    {
        obj.insert("error".to_string(), json!(err));
    }
    obj.insert(
        "steps".to_string(),
        state.get("steps").cloned().unwrap_or_else(|| json!([])),
    );
    obj.insert(
        "outputs".to_string(),
        state.get("outputs").cloned().unwrap_or_else(|| json!([])),
    );
    obj.insert("createdAt".to_string(), json!(row.created_at));
    obj.insert("updatedAt".to_string(), json!(row.updated_at));
    Value::Object(obj)
}

async fn list_operations(_: TemplateState) -> ApiResult<Value> {
    Ok(ok(json!({ "operations": core_operations() })))
}

async fn list_canvas_workflows(TemplateState(state): TemplateState) -> ApiResult<Value> {
    let rows = repo::list_workflows(state.db.pool(), &state.workspace_id, 500).await?;
    let workflows: Vec<Value> = rows.iter().map(workflow_row_to_dto).collect();
    Ok(ok(json!({ "workflows": workflows })))
}

async fn create_canvas_workflow(
    TemplateState(state): TemplateState,
    Json(req): Json<CreateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let name = validate_metadata(&req.name, &req.description)?;
    let def = verified_definition(&state, req.definition).await?;
    let def_json = serde_json::to_string(&def).map_err(AppError::internal)?;
    let row = repo::create_workflow_with_definition(
        state.db.pool(),
        &state.workspace_id,
        name,
        req.description,
        def_json,
    )
    .await?;
    Ok(ok(workflow_row_to_dto(&row)))
}

async fn get_canvas_workflow(
    TemplateState(state): TemplateState,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let row = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;
    Ok(ok(workflow_row_to_dto(&row)))
}

async fn get_workflow_editor(
    TemplateState(state): TemplateState,
    Path(id): Path<String>,
    Query(query): Query<EditorQuery>,
) -> ApiResult<Value> {
    let wf = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;

    let workflow_dto = if let Some(raw_rev) = query.revision.as_deref().filter(|s| !s.is_empty()) {
        let rev_num = raw_rev
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or_else(|| AppError::bad_request("工作流版本必须为正整数"))?;
        if rev_num == wf.revision.max(1) {
            workflow_row_to_dto(&wf)
        } else {
            let rev = repo::get_workflow_revision(state.db.pool(), &state.workspace_id, &id, rev_num)
                .await?
                .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
            revision_row_to_dto(&wf, &rev)
        }
    } else {
        workflow_row_to_dto(&wf)
    };

    Ok(ok(json!({
        "workflow": workflow_dto,
        "operations": core_operations(),
    })))
}

async fn update_canvas_workflow(
    TemplateState(state): TemplateState,
    Path(id): Path<String>,
    Json(req): Json<UpdateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let name = validate_metadata(&req.name, &req.description)?;
    let expected_revision = req
        .expected_revision
        .filter(|n| *n >= 1)
        .ok_or_else(|| AppError::bad_request("缺少有效的 expectedRevision"))?;
    let def = verified_definition(&state, req.definition).await?;
    let def_json = serde_json::to_string(&def).map_err(AppError::internal)?;
    let updated = repo::update_workflow_with_revision(
        state.db.pool(),
        &state.workspace_id,
        &id,
        name,
        req.description,
        def_json,
        expected_revision,
    )
    .await?
    .ok_or_else(|| AppError::not_found("工作流不存在"))?;
    Ok(ok(workflow_row_to_dto(&updated)))
}

async fn delete_canvas_workflow(
    TemplateState(state): TemplateState,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let deleted = repo::delete_workflow(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("工作流不存在").into());
    }
    Ok(ok(json!({ "id": id })))
}

async fn validate_canvas_workflow(
    TemplateState(state): TemplateState,
    Json(req): Json<ValidateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    if let Some(template_id) = req
        .template_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let wf = repo::get_workflow(state.db.pool(), &state.workspace_id, template_id)
            .await?
            .ok_or_else(|| AppError::not_found("工作流不存在"))?;
        if let Some(rev_num) = req.template_revision {
            if rev_num < 1 {
                return Err(AppError::bad_request("编辑校验需要有效的模板版本").into());
            }
            if rev_num != wf.revision.max(1) {
                let exists =
                    repo::get_workflow_revision(state.db.pool(), &state.workspace_id, template_id, rev_num)
                        .await?;
                if exists.is_none() {
                    return Err(AppError::not_found("工作流或运行记录不存在").into());
                }
            }
        }
    }
    let def = verified_definition(&state, req.definition).await?;
    Ok(ok(json!({
        "valid": true,
        "definition": def,
    })))
}

async fn list_workflow_runs(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let _wf = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;
    let rows = repo::list_workflow_runs(state.db.pool(), &state.workspace_id, &id).await?;
    let runs: Vec<Value> = rows.iter().map(run_row_to_dto).collect();
    Ok(ok(json!({ "runs": runs })))
}

async fn start_workflow_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<StartWorkflowRunRequest>,
) -> ApiResult<Value> {
    let wf = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;

    let client_op = req.client_operation_id.trim();
    if !client_op.is_empty()
        && let Some(existing) =
            repo::get_workflow_run_by_operation(state.db.pool(), &state.workspace_id, client_op).await?
    {
        if existing.template_id != id {
            return Err(AppError::conflict("clientOperationId 已被其他工作流运行占用").into());
        }
        return Ok(ok(run_row_to_dto(&existing)));
    }

    let (target_rev, target_name, def_json) = if let Some(rev_num) = req.template_revision {
        if rev_num < 1 {
            return Err(AppError::bad_request("工作流版本必须为正整数").into());
        }
        if rev_num == wf.revision.max(1) {
            (rev_num, wf.name.clone(), wf.definition_json.clone())
        } else {
            let rev = repo::get_workflow_revision(state.db.pool(), &state.workspace_id, &id, rev_num)
                .await?
                .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
            (rev.revision, rev.name, rev.definition_json)
        }
    } else {
        (wf.revision.max(1), wf.name.clone(), wf.definition_json.clone())
    };

    let definition = normalize_definition(parse_stored_definition(&def_json))?;
    let inputs = input_values(&state, &definition, Some(&req.inputs)).await?;
    let def_json = definition.to_string();
    let state_value = build_initial_run_state(&definition, inputs);
    let state_json = serde_json::to_string(&state_value).map_err(AppError::internal)?;
    let op_id = (!client_op.is_empty()).then(|| client_op.to_string());

    let run = match repo::create_workflow_run_with_op(
        state.db.pool(),
        &state.workspace_id,
        op_id.clone(),
        &id,
        target_rev,
        target_name,
        def_json,
        state_json,
        "queued".to_string(),
    )
    .await
    {
        Ok(row) => row,
        Err(err) => {
            if let Some(op) = op_id
                && let Some(existing) =
                    repo::get_workflow_run_by_operation(state.db.pool(), &state.workspace_id, &op).await?
            {
                if existing.template_id != id {
                    return Err(AppError::conflict("clientOperationId 已被其他工作流运行占用").into());
                }
                return Ok(ok(run_row_to_dto(&existing)));
            }
            return Err(err.into());
        }
    };

    crate::workflow_executor::spawn_workflow_run(state, run.clone());
    Ok(ok(run_row_to_dto(&run)))
}

async fn get_workflow_run(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    Ok(ok(run_row_to_dto(&row)))
}

async fn transition(
    state: &AppState,
    mut row: CanvasWorkflowRunRow,
    status: &str,
    run_state: Map<String, Value>,
) -> Result<CanvasWorkflowRunRow, ApiError> {
    let next_state = Value::Object(run_state).to_string();
    if !repo::transition_workflow_run(state.db.pool(), &mut row, status, next_state).await? {
        return Err(AppError::conflict("工作流运行状态已变更，请刷新后重试").into());
    }
    Ok(row)
}

async fn retry_workflow_run(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    if !matches!(row.status.as_str(), "failed" | "cancelled") {
        return Err(AppError::bad_request("当前运行状态不支持重试").into());
    }

    let mut run_state = parse_run_state(&row.state_json);
    // 用本次运行冻结的模板重新确认输入归属，不依赖前端附带媒体类型。
    let definition = normalize_definition(parse_stored_definition(&row.definition_json))?;
    let inputs = input_values(&state, &definition, Some(run_state.get("inputs").unwrap_or(&Value::Null))).await?;
    run_state.insert("inputs".into(), inputs);
    run_state.remove("error");
    if let Some(steps) = run_state.get_mut("steps").and_then(Value::as_array_mut) {
        for step in steps {
            if let Some(obj) = step.as_object_mut() {
                let st = obj.get("status").and_then(Value::as_str).unwrap_or("");
                if matches!(st, "failed" | "cancelled") {
                    obj.insert("status".to_string(), json!("pending"));
                    obj.remove("error");
                }
            }
        }
    }
    let updated = transition(&state, row, "queued", run_state).await?;
    crate::workflow_executor::spawn_workflow_run(state, updated.clone());
    Ok(ok(run_row_to_dto(&updated)))
}

async fn cancel_workflow_run(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    if row.status == "cancelled" {
        return Ok(ok(run_row_to_dto(&row)));
    }
    if matches!(row.status.as_str(), "succeeded" | "failed") {
        return Err(AppError::bad_request("当前运行已结束，无法取消").into());
    }

    let mut run_state = parse_run_state(&row.state_json);
    if let Some(steps) = run_state.get_mut("steps").and_then(Value::as_array_mut) {
        for step in steps {
            if let Some(obj) = step.as_object_mut() {
                let st = obj.get("status").and_then(Value::as_str).unwrap_or("");
                if matches!(st, "pending" | "running" | "waiting_selection") {
                    obj.insert("status".to_string(), json!("cancelled"));
                }
            }
        }
    }
    let updated = transition(&state, row, "cancelled", run_state).await?;
    Ok(ok(run_row_to_dto(&updated)))
}

async fn select_workflow_image(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SelectWorkflowImageRequest>,
) -> ApiResult<Value> {
    let node_id = req.node_id.trim();
    let resource_id = req.resource_id.trim();
    if node_id.is_empty() || resource_id.is_empty() {
        return Err(AppError::bad_request("请选择图片").into());
    }

    let row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    let mut run_state = parse_run_state(&row.state_json);

    if row.status != "running" {
        return Err(AppError::bad_request("当前运行状态不支持选图").into());
    }
    let mut found_step = false;
    let mut all_succeeded = true;
    if let Some(steps) = run_state.get_mut("steps").and_then(Value::as_array_mut) {
        for step in steps {
            if let Some(obj) = step.as_object_mut() {
                if obj.get("nodeId").and_then(Value::as_str) == Some(node_id) {
                    found_step = true;
                    let st = obj.get("status").and_then(Value::as_str).unwrap_or("");
                    if st != "waiting_selection" {
                        return Err(AppError::bad_request("当前步骤不在等待选图状态").into());
                    }
                    if let Some(candidates) = obj.get("candidates").and_then(Value::as_array)
                        && !candidates.is_empty()
                        && !candidates
                            .iter()
                            .any(|c| c.get("resourceId").and_then(Value::as_str) == Some(resource_id))
                    {
                        return Err(AppError::bad_request("所选图片不在候选列表中").into());
                    }
                    obj.insert("resourceId".to_string(), json!(resource_id));
                    obj.insert(
                        "output".to_string(),
                        json!({"resourceId": resource_id, "mediaType": "image"}),
                    );
                    obj.insert("status".to_string(), json!("succeeded"));
                }
                if obj.get("status").and_then(Value::as_str) != Some("succeeded") {
                    all_succeeded = false;
                }
            }
        }
    }
    if !found_step {
        return Err(AppError::not_found("未找到对应的工作流步骤").into());
    }

    let definition = parse_stored_definition(&row.definition_json);
    let is_output_node = definition
        .get("outputNodeIds")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(node_id)));
    if is_output_node && let Some(outputs) = run_state.get_mut("outputs").and_then(Value::as_array_mut) {
        outputs.retain(|o| o.get("nodeId").and_then(Value::as_str) != Some(node_id));
        outputs.push(json!({
            "nodeId": node_id,
            "mediaType": "image",
            "resourceId": resource_id,
        }));
    }

    let next_status = if all_succeeded { "succeeded" } else { "running" };
    let updated = transition(&state, row, next_status, run_state).await?;
    if updated.status == "running" {
        crate::workflow_executor::spawn_workflow_run(state, updated.clone());
    }
    Ok(ok(run_row_to_dto(&updated)))
}

fn template_routes() -> Router<AppState> {
    Router::new()
        .route("/canvas-workflow-operations", get(list_operations))
        .route(
            "/canvas-workflows",
            get(list_canvas_workflows).post(create_canvas_workflow),
        )
        .route("/canvas-workflows/validate", post(validate_canvas_workflow))
        .route(
            "/canvas-workflows/{id}",
            get(get_canvas_workflow)
                .put(update_canvas_workflow)
                .delete(delete_canvas_workflow),
        )
        .route("/canvas-workflows/{id}/editor", get(get_workflow_editor))
}

pub fn routes() -> Router<AppState> {
    // 团队仅开放模板编辑。运行仍走单独的计费和权限流程。
    template_routes()
        .nest("/team", template_routes().layer(Extension(TeamTemplate)))
        .route(
            "/canvas-workflows/{id}/runs",
            get(list_workflow_runs).post(start_workflow_run),
        )
        .route("/canvas-workflow-runs/{id}", get(get_workflow_run))
        .route("/canvas-workflow-runs/{id}/retry", post(retry_workflow_run))
        .route("/canvas-workflow-runs/{id}/cancel", post(cancel_workflow_run))
        .route(
            "/canvas-workflow-runs/{id}/select-image",
            post(select_workflow_image),
        )
}
