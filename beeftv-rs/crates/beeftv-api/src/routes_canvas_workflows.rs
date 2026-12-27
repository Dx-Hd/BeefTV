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

use crate::{ApiError, ApiResult, AppState, ok, routes_team_workspace::team_scope};
use axum::{
    Extension, Json,
    extract::{FromRequestParts, Path, Query, State},
    http::{Method, request::Parts},
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow},
    repo,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
#[path = "workflow_definition.rs"]
pub(crate) mod definition;
use definition::{
    input_values, normalize_definition, operations, parse_stored_definition, recipes,
    validate_metadata,
};

#[derive(Clone)]
struct TeamTemplate;

struct TemplateState(AppState, bool);

impl FromRequestParts<AppState> for TemplateState {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if parts.extensions.get::<TeamTemplate>().is_some() {
            let write = !matches!(parts.method, Method::GET | Method::HEAD);
            return Ok(Self(team_scope(state, &parts.headers, write).await?, true));
        }
        Ok(Self(state.clone(), false))
    }
}

async fn verified_definition(
    state: &AppState,
    raw: Value,
    team: bool,
    previous: Option<(&str, i64, bool)>,
) -> Result<(Value, repo::workflow_recipes::Snapshot), ApiError> {
    let mut definition = normalize_definition(raw, team)?;
    let (prior, cipher) = if let Some((id, version, update)) = previous {
        let wf = repo::get_workflow(state.db.pool(), &state.workspace_id, id)
            .await?
            .ok_or_else(|| AppError::not_found("工作流不存在"))?;
        if update && version != wf.revision.max(1) {
            return Err(AppError::conflict("工作流已更新，请保留草稿后重新载入").into());
        }
        if version == wf.revision.max(1) {
            (wf.definition_json, wf.recipe_cipher)
        } else {
            let rev =
                repo::get_workflow_revision(state.db.pool(), &state.workspace_id, id, version)
                    .await?
                    .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
            (rev.definition_json, rev.recipe_cipher)
        }
    } else {
        Default::default()
    };
    let snapshot = recipes::compile(state, &mut definition, team, &prior, &cipher).await?;
    input_values(state, &definition, None).await?;
    Ok((definition, snapshot))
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

async fn list_operations(TemplateState(state, team): TemplateState) -> ApiResult<Value> {
    Ok(ok(json!({ "operations": operations(&state,team).await? })))
}

#[derive(Deserialize)]
struct LibraryQuery {
    limit: Option<i64>,
    cursor: Option<String>,
}

async fn list_canvas_workflows(
    TemplateState(state, team): TemplateState,
    query: Result<Query<LibraryQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Value> {
    let Query(q) = query.map_err(|_| AppError::bad_request("工作流分页参数无效"))?;
    let page = repo::workflow_pages::page(
        state.db.pool(),
        &state.workspace_id,
        team,
        q.limit.unwrap_or(repo::workflow_pages::MAX_LIMIT),
        q.cursor.as_deref(),
    )
    .await?;
    let mut data =
        json!({"workflows":page.rows.iter().map(workflow_row_to_dto).collect::<Vec<_>>()});
    if let Some(cursor) = page.next {
        data["nextCursor"] = json!(cursor);
    }
    Ok(ok(data))
}

async fn create_canvas_workflow(
    TemplateState(state, team): TemplateState,
    Json(req): Json<CreateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let name = validate_metadata(&req.name, &req.description)?;
    let (_, def_json) = verified_definition(&state, req.definition, team, None).await?;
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
    TemplateState(state, _): TemplateState,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let row = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;
    Ok(ok(workflow_row_to_dto(&row)))
}

async fn get_workflow_editor(
    TemplateState(state, team): TemplateState,
    Path(id): Path<String>,
    Query(query): Query<EditorQuery>,
) -> ApiResult<Value> {
    let wf = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;

    let (mut workflow_dto, cipher) =
        if let Some(raw_rev) = query.revision.as_deref().filter(|s| !s.is_empty()) {
            let rev_num = raw_rev
                .parse::<i64>()
                .ok()
                .filter(|n| *n >= 1)
                .ok_or_else(|| AppError::bad_request("工作流版本必须为正整数"))?;
            if rev_num == wf.revision.max(1) {
                (workflow_row_to_dto(&wf), wf.recipe_cipher)
            } else {
                let rev =
                    repo::get_workflow_revision(state.db.pool(), &state.workspace_id, &id, rev_num)
                        .await?
                        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
                (revision_row_to_dto(&wf, &rev), rev.recipe_cipher)
            }
        } else {
            (workflow_row_to_dto(&wf), wf.recipe_cipher)
        };
    recipes::editor(&state, &mut workflow_dto["definition"], &cipher)?;

    Ok(ok(json!({
        "workflow": workflow_dto,
        "operations": operations(&state,team).await?,
    })))
}

async fn update_canvas_workflow(
    TemplateState(state, team): TemplateState,
    Path(id): Path<String>,
    Json(req): Json<UpdateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let name = validate_metadata(&req.name, &req.description)?;
    let expected_revision = req
        .expected_revision
        .filter(|n| *n >= 1)
        .ok_or_else(|| AppError::bad_request("缺少有效的 expectedRevision"))?;
    let (_, def_json) = verified_definition(
        &state,
        req.definition,
        team,
        Some((&id, expected_revision, true)),
    )
    .await?;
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
    TemplateState(state, _): TemplateState,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let deleted = repo::delete_workflow(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("工作流不存在").into());
    }
    Ok(ok(json!({ "id": id })))
}

async fn validate_canvas_workflow(
    TemplateState(state, team): TemplateState,
    Json(req): Json<ValidateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let previous = if let Some(id) = req
        .template_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let version = match req.template_revision {
            Some(v) if v < 1 => {
                return Err(AppError::bad_request("编辑校验需要有效的模板版本").into());
            }
            Some(v) => v,
            None => repo::get_workflow(state.db.pool(), &state.workspace_id, id)
                .await?
                .ok_or_else(|| AppError::not_found("工作流不存在"))?
                .revision
                .max(1),
        };
        Some((id, version, false))
    } else {
        None
    };
    let (def, _) = verified_definition(&state, req.definition, team, previous).await?;
    Ok(ok(json!({
        "valid": true,
        "definition": def,
    })))
}

async fn list_workflow_runs(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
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
    if client_op.len() > 128 {
        return Err(AppError::bad_request("工作流运行标识过长").into());
    }
    let desired_revision = req.template_revision.unwrap_or(wf.revision.max(1));
    let inputs = if req.inputs.is_null() {
        json!({})
    } else {
        req.inputs
    };
    if !inputs.is_object() {
        return Err(AppError::bad_request("工作流输入必须为键值对象").into());
    }
    let fingerprint = beeftv_core::password::sha256_hex(&inputs.to_string());
    let replay = |existing: CanvasWorkflowRunRow| -> ApiResult<Value> {
        let previous = parse_run_state(&existing.state_json);
        if existing.template_id != id
            || existing.template_revision != desired_revision
            || previous
                .get("requestHash")
                .is_some_and(|v| v.as_str() != Some(&fingerprint))
        {
            return Err(AppError::conflict("本次运行标识已用于其他工作流、版本或输入").into());
        }
        Ok(ok(run_row_to_dto(&existing)))
    };
    if !client_op.is_empty()
        && let Some(existing) =
            repo::get_workflow_run_by_operation(state.db.pool(), &state.workspace_id, client_op)
                .await?
    {
        return replay(existing);
    }

    let (target_rev, target_name, def_json, cipher) = if let Some(rev_num) = req.template_revision {
        if rev_num < 1 {
            return Err(AppError::bad_request("工作流版本必须为正整数").into());
        }
        if rev_num == wf.revision.max(1) {
            (
                rev_num,
                wf.name.clone(),
                wf.definition_json.clone(),
                wf.recipe_cipher.clone(),
            )
        } else {
            let rev =
                repo::get_workflow_revision(state.db.pool(), &state.workspace_id, &id, rev_num)
                    .await?
                    .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
            (
                rev.revision,
                rev.name,
                rev.definition_json,
                rev.recipe_cipher,
            )
        }
    } else {
        (
            wf.revision.max(1),
            wf.name.clone(),
            wf.definition_json.clone(),
            wf.recipe_cipher.clone(),
        )
    };

    let mut definition = normalize_definition(parse_stored_definition(&def_json), false)?;
    let def_json = recipes::compile(&state, &mut definition, false, &def_json, &cipher).await?;
    for key in inputs.as_object().unwrap().keys() {
        if !definition["nodes"].as_array().is_some_and(|nodes| {
            nodes
                .iter()
                .any(|n| n["role"] == "input" && n["id"] == *key)
        }) {
            return Err(AppError::bad_request("请只为工作流输入节点提供值").into());
        }
    }
    let inputs = input_values(&state, &definition, Some(&inputs)).await?;
    let mut state_value = build_initial_run_state(&definition, inputs);
    state_value["requestHash"] = json!(fingerprint);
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
                    repo::get_workflow_run_by_operation(state.db.pool(), &state.workspace_id, &op)
                        .await?
            {
                return replay(existing);
            }
            return Err(err.into());
        }
    };

    crate::workflow_executor::spawn_workflow_run(state, run.clone());
    Ok(ok(run_row_to_dto(&run)))
}

async fn get_workflow_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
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

async fn retry_workflow_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let mut row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    if !matches!(row.status.as_str(), "failed" | "cancelled") {
        return Err(AppError::bad_request("当前运行状态不支持重试").into());
    }

    let mut run_state = parse_run_state(&row.state_json);
    // 用本次运行冻结的模板重新确认输入归属，不依赖前端附带媒体类型。
    let definition = normalize_definition(parse_stored_definition(&row.definition_json), false)?;
    let inputs = input_values(
        &state,
        &definition,
        Some(run_state.get("inputs").unwrap_or(&Value::Null)),
    )
    .await?;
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
    let next = serde_json::to_string(&run_state).map_err(AppError::internal)?;
    repo::workflow_runs::retry(state.db.pool(), &mut row, next).await?;
    state.worker.notify();
    crate::workflow_executor::spawn_workflow_run(state, row.clone());
    Ok(ok(run_row_to_dto(&row)))
}

async fn cancel_workflow_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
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
    let tasks: Vec<_> = run_state["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["status"] == "cancelled")
        .filter_map(|step| step["taskId"].as_str().map(str::to_owned))
        .collect();
    let updated = transition(&state, row, "cancelled", run_state).await?;
    for task_id in tasks {
        if repo::cancel_task(state.db.pool(), &state.workspace_id, &task_id)
            .await?
            .is_some_and(|task| task.status == "cancelled")
        {
            state.worker.cancel(&task_id).await;
        }
    }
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

    for _ in 0..6 {
        let mut row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
            .await?
            .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
        let mut run = parse_run_state(&row.state_json);
        let definition = parse_stored_definition(&row.definition_json);
        if !definition["nodes"].as_array().is_some_and(|nodes| {
            nodes.iter().any(|n| {
                n["id"] == node_id
                    && n["operationId"] == "image.select"
                    && n["mediaType"] == "image"
            })
        }) {
            return Err(AppError::bad_request("请选择本轮的选图步骤").into());
        }
        let step = run
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .and_then(|steps| steps.iter_mut().find(|s| s["nodeId"] == node_id))
            .ok_or_else(|| AppError::not_found("未找到选图步骤"))?;
        if step["status"] == "succeeded" && matches!(row.status.as_str(), "running" | "succeeded") {
            if step["resourceId"] == resource_id {
                return Ok(ok(run_row_to_dto(&row)));
            }
            return Err(AppError::conflict("此步骤已确认另一张图片，请刷新运行记录").into());
        }
        if row.status != "running" || step["status"] != "waiting_selection" {
            return Err(AppError::bad_request("当前步骤不在等待选图").into());
        }
        let candidate = step["candidates"]
            .as_array()
            .and_then(|items| items.iter().find(|v| v["resourceId"] == resource_id))
            .cloned()
            .ok_or_else(|| AppError::bad_request("所选图片不在本轮候选列表中"))?;
        let mut output = json!({"mediaType":"image","resourceId":resource_id});
        for key in ["outputIndex", "sourceNodeId"] {
            if let Some(field) = candidate.get(key) {
                output[key] = field.clone();
                step[key] = field.clone();
            }
        }
        step["resourceId"] = json!(resource_id);
        step["status"] = json!("succeeded");
        step["output"] = output;
        let done = crate::workflow_executor::project_outputs(&definition, &mut run);
        let status = if done { "succeeded" } else { "running" };
        let next = serde_json::to_string(&run).map_err(AppError::internal)?;
        if repo::workflow_runs::select(state.db.pool(), &mut row, resource_id, status, next).await?
        {
            if !done {
                crate::workflow_executor::spawn_workflow_run(state, row.clone());
            }
            return Ok(ok(run_row_to_dto(&row)));
        }
    }
    Err(AppError::conflict("工作流状态已变化，请重新核对").into())
}

fn template_routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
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

pub(crate) fn routes() -> crate::ApiRoutes {
    // 团队仅开放模板编辑。运行仍走单独的计费和权限流程。
    template_routes()
        .nest("/team", template_routes().layer(Extension(TeamTemplate)))
        .route(
            "/canvas-workflows/{id}/runs",
            get(list_workflow_runs).post(start_workflow_run),
        )
        .route("/canvas-workflow-runs/{id}", get(get_workflow_run))
        .route("/canvas-workflow-runs/{id}/retry", post(retry_workflow_run))
        .route(
            "/canvas-workflow-runs/{id}/cancel",
            post(cancel_workflow_run),
        )
        .route(
            "/canvas-workflow-runs/{id}/select-image",
            post(select_workflow_image),
        )
}
