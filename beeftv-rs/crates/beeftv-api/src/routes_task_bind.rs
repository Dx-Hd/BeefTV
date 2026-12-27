//! `POST /api/ops/canvas.task.bind`：将已成功的任务产物幂等绑定到画布节点。
//! 对齐 `backend/internal/operations/task_bind.go` 与 `backend/internal/canvas/task_bind.go`。

use crate::routes_canvas_compat::{canvas_row_to_frontend_project, notify_canvas_updated};
use crate::{ApiError, AppState};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{models::TaskRow, repo, repo_operations::{self, Operation}, DbError};
use serde_json::{json, Map, Value};

use beeftv_tasks::canvas_binding::{ResolvedBindOutput, apply_generation_bind_metadata, node_has_effect_key};

fn require_non_empty_param(params: &Value, key: &str) -> Result<String, AppError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| AppError::bad_request(format!("缺少 params.{key}")))
}

fn extract_resource_id_from_url(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url).trim();
    let rest = path
        .strip_prefix("/api/resources/")
        .or_else(|| path.strip_prefix("/resources/"))?;
    let id = rest
        .strip_suffix("/content")
        .or_else(|| rest.strip_suffix("/file"))?;
    let id = id.trim().trim_matches('/');
    if id.is_empty() || id.contains('/') {
        None
    } else {
        Some(id.to_string())
    }
}

fn infer_media_type(raw_kind: Option<&str>, task_type: &str, result_val: &Value) -> String {
    let normalized = raw_kind.unwrap_or_default().trim().to_ascii_lowercase();
    if matches!(normalized.as_str(), "video" | "image" | "audio" | "text") {
        return normalized;
    }
    if let Some(mode) = result_val
        .get("mode")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        && matches!(mode.as_str(), "video" | "image" | "audio" | "text")
    {
        return mode;
    }
    match task_type.trim().to_ascii_lowercase().as_str() {
        "canvas_video" | "video" | "timeline_render" => "video".to_string(),
        "canvas_image" | "image" => "image".to_string(),
        "canvas_audio" | "audio" => "audio".to_string(),
        _ => "text".to_string(),
    }
}

fn populate_from_media_obj(out: &mut ResolvedBindOutput, obj: &Map<String, Value>) {
    if let Some(rid) = obj
        .get("resourceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.resource_id = rid.to_string();
    }
    if let Some(sk) = obj
        .get("storageKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.storage_key = sk.to_string();
        if out.resource_id.is_empty()
            && let Some(rid) = sk.strip_prefix("resource:")
            && !rid.trim().is_empty()
        {
            out.resource_id = rid.trim().to_string();
        }
    }
    if let Some(url) = obj
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if out.resource_id.is_empty()
            && let Some(rid) = extract_resource_id_from_url(url)
        {
            out.resource_id = rid;
        }
        out.content = url.to_string();
    } else if let Some(data_url) = obj
        .get("dataUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.content = data_url.to_string();
    }
    if let Some(mime) = obj
        .get("mimeType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.mime_type = mime.to_string();
    }
    if let Some(bytes) = obj.get("bytes").and_then(Value::as_i64).filter(|v| *v > 0) {
        out.bytes = bytes;
    }
    if let Some(w) = obj.get("width").and_then(Value::as_i64).filter(|v| *v > 0) {
        out.width = w;
    }
    if let Some(h) = obj.get("height").and_then(Value::as_i64).filter(|v| *v > 0) {
        out.height = h;
    }
    if let Some(d) = obj
        .get("durationMs")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        out.duration_ms = d;
    }
}

pub(crate) fn resolve_task_output(
    result_val: &Value,
    task: &TaskRow,
    output_index: usize,
) -> ResolvedBindOutput {
    let mut out = ResolvedBindOutput::default();
    if let Some(item) = result_val
        .get("outputs")
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(output_index))
        .and_then(Value::as_object)
    {
        out.media_type = infer_media_type(
            item.get("kind").and_then(Value::as_str),
            &task.task_type,
            result_val,
        );
        if out.media_type == "text" {
            out.content = item
                .get("text")
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| task.text_draft.clone());
        } else {
            populate_from_media_obj(&mut out, item);
        }
        return out;
    }

    let mode = infer_media_type(None, &task.task_type, result_val);
    out.media_type = mode.clone();
    if mode == "video"
        && output_index == 0
        && let Some(obj) = result_val.get("video").and_then(Value::as_object)
    {
        populate_from_media_obj(&mut out, obj);
    } else if mode == "image"
        && let Some(obj) = result_val
            .get("images")
            .and_then(Value::as_array)
            .and_then(|arr| arr.get(output_index))
            .and_then(Value::as_object)
    {
        populate_from_media_obj(&mut out, obj);
    } else if mode == "audio"
        && output_index == 0
        && let Some(obj) = result_val.get("audio").and_then(Value::as_object)
    {
        populate_from_media_obj(&mut out, obj);
    } else if mode == "text" {
        out.content = result_val
            .get("text")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| task.text_draft.clone());
    }
    out
}

pub(crate) fn complete_output(resolved: &mut ResolvedBindOutput, res_row: beeftv_db::models::ResourceRow) {
    if resolved.bytes <= 0 && res_row.size > 0 {
        resolved.bytes = res_row.size;
    }
    if resolved.mime_type.is_empty() && !res_row.mime_type.trim().is_empty() {
        resolved.mime_type = res_row.mime_type;
    }
    if resolved.width <= 0 && res_row.width > 0 {
        resolved.width = res_row.width;
    }
    if resolved.height <= 0 && res_row.height > 0 {
        resolved.height = res_row.height;
    }
    if resolved.duration_ms <= 0 && res_row.duration_ms > 0 {
        resolved.duration_ms = res_row.duration_ms;
    }
    resolved.storage_key = format!("resource:{}", resolved.resource_id);
    resolved.content = format!("/api/resources/{}/file", resolved.resource_id);
}

pub(crate) async fn op_canvas_task_bind(
    state: &AppState,
    op: &Operation,
    task: &TaskRow,
    resolved: Option<ResolvedBindOutput>,
    params: &Value,
    projection: Option<i64>,
) -> Result<Value, ApiError> {
    let canvas_id = require_non_empty_param(params, "canvasId")?;
    let task_id = require_non_empty_param(params, "taskId")?;
    let node_id = require_non_empty_param(params, "nodeId")?;
    let output_index = params.get("outputIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
    let effect_key = op.id.as_str();

    match task.status.as_str() {
        "succeeded" => {}
        "queued" | "running" => {
            return Err(AppError::conflict("任务尚未完成，产物暂未就绪")
                .with_reason(ErrorReason::Custom("output_not_ready".to_string()))
                .into());
        }
        _ => {
            return Err(AppError::bad_request("只有成功的任务才能绑定到画布").into());
        }
    }

    let resolved = resolved.ok_or_else(|| AppError::conflict("尚无可用的任务结果"))?;

    if resolved.media_type != "text" && resolved.storage_key.is_empty() && resolved.content.is_empty() {
        return Err(AppError::bad_request("任务缺少可绑定的产物").into());
    }

    if resolved.media_type == "text" && (output_index != 0 || resolved.content.trim().is_empty()) {
        return Err(AppError::bad_request("任务没有对应的文本产物").into());
    }
    let (mut out, saved) = repo_operations::edit(state.db.pool(), op, &canvas_id, None, None, |doc| {
        let mut receipt = json!({
            "applied":false, "canvasId":canvas_id, "nodeId":node_id, "taskId":task_id,
            "outputIndex":output_index, "effectKey":effect_key, "mediaType":resolved.media_type,
            "alreadyBound":false,
        });
        let Some(node) = doc["nodes"]
            .as_array_mut()
            .and_then(|nodes| nodes.iter_mut().find(|n| n["id"] == node_id))
        else {
            // The UI must be able to clear a stale delivery without recreating a deleted node.
            return Ok(receipt);
        };
        if node["type"] != resolved.media_type {
            return Err(DbError::Invalid("任务与目标节点类型不匹配".into()));
        }
        if node["metadata"]["taskId"] != task.id && !empty_video_target(task, &canvas_id, node) {
            return Err(DbError::Conflict("目标节点已变化，未覆盖当前结果".into()));
        }
        if node["metadata"].is_null() {
            node["metadata"] = json!({})
        }
        let metadata = node["metadata"]
            .as_object_mut()
            .ok_or_else(|| DbError::Invalid("画布节点格式无效".into()))?;
        let same = node_has_effect_key(metadata, effect_key)
            && metadata.get("status").and_then(Value::as_str) == Some("success")
            && metadata.get("taskId").and_then(Value::as_str) == Some(&task_id)
            && (resolved.storage_key.is_empty()
                || metadata.get("storageKey").and_then(Value::as_str) == Some(&resolved.storage_key))
            && (resolved.content.is_empty()
                || metadata.get("content").and_then(Value::as_str) == Some(&resolved.content));
        if !same {
            apply_generation_bind_metadata(metadata, &task.id, &task.task_type, &resolved, effect_key);
        }
        receipt["applied"] = json!(true);
        receipt["alreadyBound"] = json!(same);
        receipt["resourceId"] = json!(resolved.resource_id);
        receipt["storageKey"] = json!(resolved.storage_key);
        receipt["content"] = json!(resolved.content);
        Ok(receipt)
    })
    .await
    .map_err(|e| match e {
        DbError::Conflict(m) if m.starts_with("目标节点") => {
            ApiError(AppError::conflict(m).with_reason(ErrorReason::Custom("node_task_mismatch".into())))
        }
        other => other.into(),
    })?;
    let wrote = saved.is_some();
    let row = if let Some(saved) = saved {
        notify_canvas_updated(&saved);
        saved
    } else {
        repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id)
            .await?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?
    };
    let doc = canvas_row_to_frontend_project(&row);
    let replayed = out["replayed"] == true;
    out["revision"] = json!(row.revision);
    let result = &mut out["result"];
    let historical = result.take();
    *result = json!({"canvasId":canvas_id,"nodeId":node_id,"taskId":task_id,
        "outputIndex":output_index,"effectKey":effect_key,"mediaType":resolved.media_type,
        "revision":row.revision,"applied":false,"alreadyBound":false,"bindingStatus":"deleted"});
    if let Some(node) = doc["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|v| v["id"] == node_id))
    {
        result["node"] = node.clone();
        let meta = &node["metadata"];
        if historical["applied"] != true
            || meta["taskId"] != task.id
            || node["type"] != resolved.media_type
        {
            result["bindingStatus"] = json!("replaced");
        } else if resolved.media_type != "text"
            && ["storageKey", "content", "resourceId", "assetId", "url", "dataUrl"]
                .iter()
                .all(|k| meta[*k].as_str().is_none_or(str::is_empty))
        {
            result["bindingStatus"] = json!("cleared");
        } else {
            result["bindingStatus"] = json!("bound");
            result["applied"] = json!(true);
            result["alreadyBound"] = json!(replayed || historical["alreadyBound"] == true);
            for key in ["storageKey", "content", "assetId", "resourceId"] {
                if let Some(v) = meta.get(key) {
                    result[key] = v.clone()
                }
            }
            if let Some(resource) = meta["storageKey"]
                .as_str()
                .and_then(|v| v.strip_prefix("resource:"))
            {
                result["resourceId"] = json!(resource)
            }
        }
    }
    result["historical"] = historical;
    // 只有刚刚写入且请求方持有紧邻的上一版时，才能用单节点还原整张画布。
    // 操作号重放、并发修改、删除和用户清空均返回当前整图。
    if wrote && !replayed && result["bindingStatus"] == "bound"
        && projection.is_some_and(|rev| rev.checked_add(1) == Some(row.revision))
    {
        result["projectionRevision"] = json!(projection);
        result["updatedAt"] = json!(row.updated_at);
    } else {
        result["canvas"] = doc;
    }
    Ok(out)
}

fn empty_video_target(task: &TaskRow, canvas: &str, node: &Value) -> bool {
    if node["type"] != "video" || task.project_id != canvas {
        return false;
    }
    for item in [node, &node["metadata"]] {
        if [
            "taskId",
            "content",
            "storageKey",
            "assetId",
            "resourceId",
            "url",
            "dataUrl",
        ]
        .iter()
        .any(|k| !item[*k].is_null() && item[*k] != "")
        {
            return false;
        }
    }
    if task.task_type == "timeline_render" && task.provider == "local" && task.model == "ffmpeg" {
        return true;
    }
    let Some(op) = task.client_operation_id.as_deref().filter(|id| !id.is_empty()) else {
        return false;
    };
    let input: Value = serde_json::from_str(&task.input_json).unwrap_or_default();
    matches!(task.task_type.as_str(), "depth_capture" | "canvas_video")
        && node["metadata"]["taskClientOperationId"] == op
        && input["metadata"]["nodeId"] == node["id"]
        && input["metadata"]["source"] == "canvas"
}
