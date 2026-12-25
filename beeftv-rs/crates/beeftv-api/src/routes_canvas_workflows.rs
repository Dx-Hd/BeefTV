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

use crate::{ok, ApiResult, AppState};
use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow},
    repo,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashSet;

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

fn core_operations() -> Vec<Value> {
    let generate_inputs = json!([
        { "id": "prompt", "label": "提示词", "mediaType": "text", "required": false, "multiple": true },
        { "id": "referenceImages", "label": "参考图片", "mediaType": "image", "required": false, "multiple": true },
        { "id": "referenceVideos", "label": "参考视频", "mediaType": "video", "required": false, "multiple": true },
        { "id": "referenceAudios", "label": "参考音频", "mediaType": "audio", "required": false, "multiple": true }
    ]);

    let mut ops = Vec::new();
    for (kind, name) in [
        ("image", "生成图片"),
        ("video", "生成视频"),
        ("audio", "生成音频"),
        ("text", "生成文本"),
    ] {
        let mut fields = vec![
            json!({ "key": "modelOption", "label": "模型", "type": "select" }),
            json!({ "key": "prompt", "label": "提示词", "type": "textarea" }),
            json!({ "key": "size", "label": "尺寸", "type": "string" }),
            json!({ "key": "quality", "label": "质量", "type": "string" }),
            json!({ "key": "videoSeconds", "label": "时长", "type": "number" }),
            json!({ "key": "seed", "label": "种子", "type": "number" }),
        ];
        if kind == "video" {
            fields.push(json!({ "key": "vquality", "label": "清晰度", "type": "select" }));
        }
        ops.push(json!({
            "id": format!("generate.{kind}"),
            "version": 1,
            "name": name,
            "outputType": kind,
            "inputs": generate_inputs,
            "fields": fields,
        }));
    }

    ops.push(json!({
        "id": "video.depth",
        "version": 1,
        "name": "深度动作捕捉",
        "outputType": "video",
        "inputs": [
            { "id": "video", "label": "视频", "mediaType": "video", "required": true, "multiple": false }
        ],
        "fields": [],
    }));
    ops.push(json!({
        "id": "video.trim",
        "version": 1,
        "name": "视频剪辑",
        "outputType": "video",
        "inputs": [
            { "id": "video", "label": "视频", "mediaType": "video", "required": true, "multiple": false }
        ],
        "fields": [
            { "key": "startSeconds", "label": "开始秒数", "type": "number" },
            { "key": "endSeconds", "label": "结束秒数", "type": "number" }
        ],
    }));
    ops.push(json!({
        "id": "video.merge",
        "version": 1,
        "name": "合并选中视频",
        "outputType": "video",
        "inputs": [
            { "id": "videos", "label": "视频片段", "mediaType": "video", "required": true, "multiple": true }
        ],
        "fields": [],
    }));

    ops
}

fn default_definition() -> Value {
    json!({
        "version": 1,
        "nodes": [],
        "edges": [],
        "outputNodeIds": [],
    })
}

fn validate_metadata(name: &str, description: &str) -> Result<String, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 || description.len() > 4000 {
        return Err(AppError::bad_request(
            "请输入 1–100 字的工作流名称，说明不超过 4000 字节",
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_definition(raw: Value) -> Result<Value, AppError> {
    let mut obj = match raw {
        Value::Null => return Ok(default_definition()),
        Value::Object(map) => map,
        _ => return Err(AppError::bad_request("工作流定义必须是 JSON 对象")),
    };

    match obj.get("version") {
        None | Some(Value::Null) => {
            obj.insert("version".to_string(), json!(1));
        }
        Some(v) if v.as_i64() == Some(0) => {
            obj.insert("version".to_string(), json!(1));
        }
        Some(v) if v.as_i64() == Some(1) => {}
        Some(_) => {
            return Err(AppError::bad_request("工作流定义仅支持版本 1"));
        }
    }

    let nodes = match obj.remove("nodes") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(AppError::bad_request("工作流 nodes 必须是数组")),
    };
    if nodes.len() > 100 {
        return Err(AppError::bad_request("工作流节点数不能超过 100 个"));
    }

    let mut normalized_nodes = Vec::with_capacity(nodes.len());
    let mut node_ids = HashSet::with_capacity(nodes.len());
    for node in nodes {
        let mut node_obj = match node {
            Value::Object(map) => map,
            _ => return Err(AppError::bad_request("工作流节点必须是对象")),
        };
        let id = node_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if id.is_empty() || id.len() > 128 {
            return Err(AppError::bad_request("工作流节点 ID 无效"));
        }
        if !node_ids.insert(id.to_string()) {
            return Err(AppError::bad_request(format!("节点 ID 重复：{id}")));
        }
        let media_type = node_obj
            .get("mediaType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !matches!(media_type, "image" | "video" | "audio" | "text") {
            return Err(AppError::bad_request(format!(
                "节点 {id} 的素材类型不支持"
            )));
        }
        let role = node_obj.get("role").and_then(Value::as_str).unwrap_or("");
        match role {
            "generation" => {
                let op_id = format!("generate.{media_type}");
                node_obj.insert("role".to_string(), json!("operation"));
                node_obj
                    .entry("operationId".to_string())
                    .or_insert_with(|| json!(op_id));
                node_obj
                    .entry("operationVersion".to_string())
                    .or_insert_with(|| json!(1));
            }
            "depth" => {
                node_obj.insert("role".to_string(), json!("operation"));
                node_obj
                    .entry("operationId".to_string())
                    .or_insert_with(|| json!("video.depth"));
                node_obj
                    .entry("operationVersion".to_string())
                    .or_insert_with(|| json!(1));
            }
            "input" | "constant" | "operation" => {}
            _ => {
                return Err(AppError::bad_request(format!("节点 {id} 的角色不支持")));
            }
        }
        normalized_nodes.push(Value::Object(node_obj));
    }

    let edges = match obj.remove("edges") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(AppError::bad_request("工作流 edges 必须是数组")),
    };
    if edges.len() > 500 {
        return Err(AppError::bad_request("工作流连线数不能超过 500 条"));
    }

    let mut normalized_edges = Vec::with_capacity(edges.len());
    for edge in edges {
        let mut edge_obj = match edge {
            Value::Object(map) => map,
            _ => return Err(AppError::bad_request("工作流连线必须是对象")),
        };
        let from_id = edge_obj
            .get("fromNodeId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let to_id = edge_obj
            .get("toNodeId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !node_ids.contains(from_id) || !node_ids.contains(to_id) || from_id == to_id {
            return Err(AppError::bad_request("工作流连线无效或引用了缺失节点"));
        }
        let has_from_port = edge_obj
            .get("fromPort")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_from_port {
            edge_obj.insert("fromPort".to_string(), json!("output"));
        }
        normalized_edges.push(Value::Object(edge_obj));
    }

    let output_node_ids = match obj.remove("outputNodeIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(AppError::bad_request("工作流 outputNodeIds 必须是数组")),
    };
    let mut normalized_outputs = Vec::with_capacity(output_node_ids.len());
    let mut seen_outputs = HashSet::new();
    for item in output_node_ids {
        let id = item
            .as_str()
            .ok_or_else(|| AppError::bad_request("工作流 outputNodeIds 元素必须是字符串"))?;
        if !node_ids.contains(id) {
            return Err(AppError::bad_request(format!(
                "工作流输出节点 {id} 不存在"
            )));
        }
        if seen_outputs.insert(id.to_string()) {
            normalized_outputs.push(json!(id));
        }
    }

    obj.insert("nodes".to_string(), Value::Array(normalized_nodes));
    obj.insert("edges".to_string(), Value::Array(normalized_edges));
    obj.insert(
        "outputNodeIds".to_string(),
        Value::Array(normalized_outputs),
    );
    Ok(Value::Object(obj))
}

fn parse_stored_definition(definition_json: &str) -> Value {
    let parsed: Value = serde_json::from_str(definition_json).unwrap_or_else(|_| default_definition());
    let mut obj = match parsed {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if obj.get("version").and_then(Value::as_i64).unwrap_or(0) < 1 {
        obj.insert("version".to_string(), json!(1));
    }
    if !matches!(obj.get("nodes"), Some(Value::Array(_))) {
        obj.insert("nodes".to_string(), json!([]));
    }
    if !matches!(obj.get("edges"), Some(Value::Array(_))) {
        obj.insert("edges".to_string(), json!([]));
    }
    if !matches!(obj.get("outputNodeIds"), Some(Value::Array(_))) {
        obj.insert("outputNodeIds".to_string(), json!([]));
    }
    Value::Object(obj)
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
    let normalized_inputs = match inputs {
        Value::Object(_) => inputs,
        _ => json!({}),
    };
    json!({
        "steps": steps,
        "outputs": [],
        "inputs": normalized_inputs,
    })
}

fn parse_run_state(state_json: &str) -> Map<String, Value> {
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

async fn list_operations() -> ApiResult<Value> {
    Ok(ok(json!({ "operations": core_operations() })))
}

async fn list_canvas_workflows(State(state): State<AppState>) -> ApiResult<Value> {
    let rows = repo::list_workflows(state.db.pool(), &state.workspace_id, 500).await?;
    let workflows: Vec<Value> = rows.iter().map(workflow_row_to_dto).collect();
    Ok(ok(json!({ "workflows": workflows })))
}

async fn create_canvas_workflow(
    State(state): State<AppState>,
    Json(req): Json<CreateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let name = validate_metadata(&req.name, &req.description)?;
    let def = normalize_definition(req.definition)?;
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
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let row = repo::get_workflow(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流不存在"))?;
    Ok(ok(workflow_row_to_dto(&row)))
}

async fn get_workflow_editor(
    State(state): State<AppState>,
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
            let rev =
                repo::get_workflow_revision(state.db.pool(), &state.workspace_id, &id, rev_num)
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
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateCanvasWorkflowRequest>,
) -> ApiResult<Value> {
    let name = validate_metadata(&req.name, &req.description)?;
    let expected_revision = req
        .expected_revision
        .filter(|n| *n >= 1)
        .ok_or_else(|| AppError::bad_request("缺少有效的 expectedRevision"))?;
    let def = normalize_definition(req.definition)?;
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
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let deleted = repo::delete_workflow(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("工作流不存在").into());
    }
    Ok(ok(json!({ "id": id })))
}

async fn validate_canvas_workflow(
    State(state): State<AppState>,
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
                let exists = repo::get_workflow_revision(
                    state.db.pool(),
                    &state.workspace_id,
                    template_id,
                    rev_num,
                )
                .await?;
                if exists.is_none() {
                    return Err(AppError::not_found("工作流或运行记录不存在").into());
                }
            }
        }
    }
    let def = normalize_definition(req.definition)?;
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
    if !client_op.is_empty()
        && let Some(existing) =
            repo::get_workflow_run_by_operation(state.db.pool(), &state.workspace_id, client_op)
                .await?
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
            let rev =
                repo::get_workflow_revision(state.db.pool(), &state.workspace_id, &id, rev_num)
                    .await?
                    .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
            (rev.revision, rev.name, rev.definition_json)
        }
    } else {
        (
            wf.revision.max(1),
            wf.name.clone(),
            wf.definition_json.clone(),
        )
    };

    let definition = parse_stored_definition(&def_json);
    let state_value = build_initial_run_state(&definition, req.inputs);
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
                if existing.template_id != id {
                    return Err(
                        AppError::conflict("clientOperationId 已被其他工作流运行占用").into(),
                    );
                }
                return Ok(ok(run_row_to_dto(&existing)));
            }
            return Err(err.into());
        }
    };

    crate::workflow_executor::spawn_workflow_run(state.clone(), run.id.clone());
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

async fn retry_workflow_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    if !matches!(row.status.as_str(), "failed" | "cancelled") {
        return Err(AppError::bad_request("当前运行状态不支持重试").into());
    }

    let mut run_state = parse_run_state(&row.state_json);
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
    let next_state = serde_json::to_string(&Value::Object(run_state)).map_err(AppError::internal)?;
    let updated = repo::update_workflow_run_state(
        state.db.pool(),
        &state.workspace_id,
        &id,
        "queued",
        &next_state,
    )
    .await?
    .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    crate::workflow_executor::spawn_workflow_run(state.clone(), updated.id.clone());
    Ok(ok(run_row_to_dto(&updated)))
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
    let next_state = serde_json::to_string(&Value::Object(run_state)).map_err(AppError::internal)?;
    let updated = repo::update_workflow_run_state(
        state.db.pool(),
        &state.workspace_id,
        &id,
        "cancelled",
        &next_state,
    )
    .await?
    .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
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
                        && !candidates.iter().any(|c| {
                            c.get("resourceId").and_then(Value::as_str) == Some(resource_id)
                        })
                    {
                        return Err(AppError::bad_request("所选图片不在候选列表中").into());
                    }
                    obj.insert("resourceId".to_string(), json!(resource_id));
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
    if is_output_node
        && let Some(outputs) = run_state.get_mut("outputs").and_then(Value::as_array_mut)
    {
        outputs.retain(|o| o.get("nodeId").and_then(Value::as_str) != Some(node_id));
        outputs.push(json!({
            "nodeId": node_id,
            "mediaType": "image",
            "resourceId": resource_id,
        }));
    }

    let next_status = if all_succeeded && row.status == "running" {
        "succeeded"
    } else {
        row.status.as_str()
    };
    let next_state = serde_json::to_string(&Value::Object(run_state)).map_err(AppError::internal)?;
    let updated = repo::update_workflow_run_state(
        state.db.pool(),
        &state.workspace_id,
        &id,
        next_status,
        &next_state,
    )
    .await?
    .ok_or_else(|| AppError::not_found("工作流或运行记录不存在"))?;
    Ok(ok(run_row_to_dto(&updated)))
}

pub fn routes() -> Router<AppState> {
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
        .route(
            "/canvas-workflows/{id}/runs",
            get(list_workflow_runs).post(start_workflow_run),
        )
        .route("/canvas-workflow-runs/{id}", get(get_workflow_run))
        .route(
            "/canvas-workflow-runs/{id}/retry",
            post(retry_workflow_run),
        )
        .route(
            "/canvas-workflow-runs/{id}/cancel",
            post(cancel_workflow_run),
        )
        .route(
            "/canvas-workflow-runs/{id}/select-image",
            post(select_workflow_image),
        )
}
