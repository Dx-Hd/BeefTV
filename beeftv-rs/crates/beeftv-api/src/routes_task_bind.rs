//! `POST /api/ops/canvas.task.bind`：将已成功的任务产物幂等绑定到画布节点。
//! 对齐 `backend/internal/operations/task_bind.go` 与 `backend/internal/canvas/task_bind.go`。

use crate::routes_canvas_compat::{
    canvas_row_to_frontend_project, notify_canvas_updated, record_canvas_snapshot_best_effort,
};
use crate::{ok, ApiResult, AppState};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{models::TaskRow, repo, DbError};
use serde_json::{json, Map, Value};

#[derive(Debug, Default)]
struct ResolvedBindOutput {
    media_type: String,
    resource_id: String,
    storage_key: String,
    content: String,
    mime_type: String,
    bytes: i64,
    width: i64,
    height: i64,
    duration_ms: i64,
}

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
        "canvas_video" | "video" => "video".to_string(),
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

fn resolve_task_output(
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

fn node_has_effect_key(metadata: &Map<String, Value>, effect_key: &str) -> bool {
    metadata
        .get("generationEffectKeys")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(effect_key)))
}

fn append_effect_key(metadata: &mut Map<String, Value>, effect_key: &str) {
    let trimmed = effect_key.trim();
    if trimmed.is_empty() {
        return;
    }
    let arr = metadata
        .entry("generationEffectKeys".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Value::Array(items) = arr {
        if !items.iter().any(|v| v.as_str() == Some(trimmed)) {
            items.push(json!(trimmed));
        }
    } else {
        *arr = json!([trimmed]);
    }
}

fn apply_generation_bind_metadata(
    metadata: &mut Map<String, Value>,
    task: &TaskRow,
    resolved: &ResolvedBindOutput,
    effect_key: &str,
) {
    let replacing_video = resolved.media_type == "video"
        && ((!resolved.storage_key.is_empty()
            && metadata.get("storageKey").and_then(Value::as_str)
                != Some(resolved.storage_key.as_str()))
            || (!resolved.content.is_empty()
                && metadata.get("content").and_then(Value::as_str)
                    != Some(resolved.content.as_str())));
    if replacing_video {
        for key in [
            "previewContent",
            "videoPreview",
            "naturalWidth",
            "naturalHeight",
            "durationMs",
            "hasAudio",
            "bytes",
            "mimeType",
            "outputParameterWarning",
        ] {
            metadata.remove(key);
        }
    }

    if !resolved.content.is_empty() {
        metadata.insert("content".to_string(), json!(resolved.content));
    }
    if !resolved.storage_key.is_empty() {
        metadata.insert("storageKey".to_string(), json!(resolved.storage_key));
    }
    if !resolved.mime_type.is_empty() {
        metadata.insert("mimeType".to_string(), json!(resolved.mime_type));
    }
    if resolved.bytes > 0 {
        metadata.insert("bytes".to_string(), json!(resolved.bytes));
    }
    if resolved.width > 0 {
        metadata.insert("naturalWidth".to_string(), json!(resolved.width));
    }
    if resolved.height > 0 {
        metadata.insert("naturalHeight".to_string(), json!(resolved.height));
    }
    if resolved.duration_ms > 0 {
        metadata.insert("durationMs".to_string(), json!(resolved.duration_ms));
    }
    if resolved.media_type != "text" {
        metadata.insert("nodeRole".to_string(), json!("result"));
        metadata.insert("resultOrigin".to_string(), json!("generated"));
    }

    metadata.insert("status".to_string(), json!("success"));
    metadata.insert("taskId".to_string(), json!(task.id));
    if !task.task_type.trim().is_empty() {
        metadata.insert("taskType".to_string(), json!(task.task_type));
    }
    metadata.insert("taskStatus".to_string(), json!("succeeded"));
    metadata.insert("taskProgress".to_string(), json!(100));
    metadata.insert(
        "taskOutcome".to_string(),
        json!({
            "phase": "ready",
            "regenerate": "allowed",
            "reason": "result_ready",
        }),
    );

    for stale_key in [
        "taskStage",
        "taskOutcomeSource",
        "generationFailure",
        "generationPreflightError",
        "errorDetails",
        "generationErrorCode",
        "resourceReloadAvailable",
        "failedPromptFingerprint",
        "failedInputFingerprint",
    ] {
        metadata.remove(stale_key);
    }

    append_effect_key(metadata, effect_key);
}

pub(crate) async fn op_canvas_task_bind(
    state: &AppState,
    op_id: String,
    params: &Value,
) -> ApiResult<Value> {
    let canvas_id = require_non_empty_param(params, "canvasId")?;
    let task_id = require_non_empty_param(params, "taskId")?;
    let node_id = require_non_empty_param(params, "nodeId")?;
    let output_index = params
        .get("outputIndex")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let effect_key = if op_id.trim().is_empty() {
        format!("attach-node:{task_id}:{node_id}:{output_index}")
    } else {
        op_id.trim().to_string()
    };

    let task = repo::get_task(state.db.pool(), &state.workspace_id, &task_id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;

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

    let result_val: Value = serde_json::from_str(&task.result_json).unwrap_or_else(|_| json!({}));
    let mut resolved = resolve_task_output(&result_val, &task, output_index);

    if !resolved.resource_id.is_empty() {
        if let Some(res_row) =
            repo::get_resource(state.db.pool(), &state.workspace_id, &resolved.resource_id).await?
        {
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
        }
        resolved.storage_key = format!("resource:{}", resolved.resource_id);
        resolved.content = format!("/api/resources/{}/file", resolved.resource_id);
    }

    if resolved.media_type != "text"
        && resolved.storage_key.is_empty()
        && resolved.content.is_empty()
    {
        return Err(AppError::bad_request("任务缺少可绑定的产物").into());
    }

    for attempt in 0..3 {
        let existing = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id)
            .await?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
        let mut doc: Value = serde_json::from_str(&existing.payload_json)
            .unwrap_or_else(|_| json!({ "nodes": [], "connections": [] }));

        let target_opt = doc
            .get_mut("nodes")
            .and_then(Value::as_array_mut)
            .and_then(|nodes| {
                nodes
                    .iter_mut()
                    .find(|n| n.get("id").and_then(Value::as_str) == Some(node_id.as_str()))
            });

        let Some(target) = target_opt else {
            let canvas_proj = canvas_row_to_frontend_project(&existing);
            return Ok(ok(json!({
                "op": "canvas.task.bind",
                "opId": op_id,
                "replayed": false,
                "revision": existing.revision,
                "caller": "manual",
                "result": {
                    "applied": false,
                    "canvasId": existing.id,
                    "nodeId": node_id,
                    "taskId": task_id,
                    "outputIndex": output_index,
                    "effectKey": effect_key,
                    "mediaType": resolved.media_type,
                    "revision": existing.revision,
                    "alreadyBound": false,
                    "bindingStatus": "deleted",
                    "canvas": canvas_proj,
                }
            })));
        };

        let target_obj = match target.as_object_mut() {
            Some(map) => map,
            None => return Err(AppError::bad_request("画布节点格式无效").into()),
        };
        let meta_val = target_obj
            .entry("metadata".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !meta_val.is_object() {
            *meta_val = Value::Object(Map::new());
        }
        let metadata = meta_val.as_object_mut().expect("metadata is object");

        let already_same_media = resolved.media_type == "text"
            || (!resolved.storage_key.is_empty()
                && metadata.get("storageKey").and_then(Value::as_str)
                    == Some(resolved.storage_key.as_str()))
            || (!resolved.content.is_empty()
                && metadata.get("content").and_then(Value::as_str)
                    == Some(resolved.content.as_str()));
        if node_has_effect_key(metadata, &effect_key)
            && metadata.get("taskId").and_then(Value::as_str) == Some(task_id.as_str())
            && already_same_media
        {
            let canvas_proj = canvas_row_to_frontend_project(&existing);
            return Ok(ok(json!({
                "op": "canvas.task.bind",
                "opId": op_id,
                "replayed": false,
                "revision": existing.revision,
                "caller": "manual",
                "result": {
                    "applied": true,
                    "canvasId": existing.id,
                    "nodeId": node_id,
                    "taskId": task_id,
                    "outputIndex": output_index,
                    "effectKey": effect_key,
                    "mediaType": resolved.media_type,
                    "resourceId": resolved.resource_id,
                    "storageKey": resolved.storage_key,
                    "content": resolved.content,
                    "revision": existing.revision,
                    "alreadyBound": true,
                    "bindingStatus": "bound",
                    "canvas": canvas_proj,
                    "node": target.clone(),
                }
            })));
        }

        apply_generation_bind_metadata(metadata, &task, &resolved, &effect_key);
        let updated_node = target.clone();
        let payload_json = serde_json::to_string(&doc).map_err(AppError::internal)?;

        match repo::update_canvas_project(
            state.db.pool(),
            &state.workspace_id,
            &canvas_id,
            None,
            Some(payload_json),
            Some(existing.revision),
        )
        .await
        {
            Ok(Some(saved)) => {
                record_canvas_snapshot_best_effort(state, &saved, "task.bind").await;
                notify_canvas_updated(&saved.id);
                let canvas_proj = canvas_row_to_frontend_project(&saved);
                return Ok(ok(json!({
                    "op": "canvas.task.bind",
                    "opId": op_id,
                    "replayed": false,
                    "revision": saved.revision,
                    "caller": "manual",
                    "result": {
                        "applied": true,
                        "canvasId": saved.id,
                        "nodeId": node_id,
                        "taskId": task_id,
                        "outputIndex": output_index,
                        "effectKey": effect_key,
                        "mediaType": resolved.media_type,
                        "resourceId": resolved.resource_id,
                        "storageKey": resolved.storage_key,
                        "content": resolved.content,
                        "revision": saved.revision,
                        "alreadyBound": false,
                        "bindingStatus": "bound",
                        "canvas": canvas_proj,
                        "node": updated_node,
                    }
                })));
            }
            Ok(None) => return Err(AppError::not_found("画布工程不存在").into()),
            Err(DbError::RevisionConflict { .. }) if attempt < 2 => continue,
            Err(err) => return Err(err.into()),
        }
    }

    Err(AppError::conflict("画布保存发生并发冲突，请稍后重试").into())
}
