//! 任务结果物化与画布节点自动交付（对应原 `taskdelivery` / `taskbinding`）。
//!
//! 职责：
//! 1. `b64_json` 与远程媒体 `url` 均统一经 `SafeHttpClient` 安全下载并原子落盘到 `LocalResourceStore`
//!    （单文件上限 256 MiB），保证 `resources` 行始终持有有效本地 `object_key`，避免临时链接过期与读取报错
//! 2. 根据 `task_bindings` 将结果通过乐观锁写回对应画布节点（遇并发冲突最多重试 3 次）

use crate::canvas_binding::{
    ResolvedBindOutput, apply_generation_bind_metadata, node_has_effect_key,
};
use base64::Engine as _;
use beeftv_db::{
    Database,
    models::TaskRow,
    repo::{self, CreateResourceInput},
};
use beeftv_media::{probe, r2, storage::LocalResourceStore};
use beeftv_providers::client::SafeHttpClient;
use beeftv_providers::plugin_runtime::MediaOutput;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const MAX_REMOTE_MEDIA_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveredItem {
    pub resource_id: String,
    pub kind: String,
    pub url: String,
    pub mime_type: String,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
}

/// 每次只物化一个产物，调用方按上游顺序保存已交付的位置。
pub(crate) async fn materialize_output(
    db: &Database,
    storage: &LocalResourceStore,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    out: &MediaOutput,
) -> Option<DeliveredItem> {
    let user_id = &task.user_id;
    let (raw_bytes, mime_hint) = if !out.b64_json.trim().is_empty() {
        let Ok(bytes) = decode_base64_payload(&out.b64_json) else {
            tracing::warn!("failed to decode b64_json media output");
            return None;
        };
        (
            bytes,
            Some(out.mime_type.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string),
        )
    } else if crate::worker::team_media::is_personal_upscale(task) && out.url.is_empty() {
        crate::worker::team_media::download_legacy(db, task).await?
    } else if !out.url.trim().is_empty() {
        match http_client
            .download_bytes_limited(out.url.trim(), MAX_REMOTE_MEDIA_BYTES)
            .await
        {
            Ok((bytes, detected_mime)) => {
                let mime = detected_mime
                    .filter(|s| !s.is_empty() && s != "application/octet-stream")
                    .or_else(|| {
                        Some(out.mime_type.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .map(ToString::to_string)
                    });
                (bytes, mime)
            }
            Err(_) => {
                tracing::warn!("failed to download remote media output for local persistence");
                return None;
            }
        }
    } else {
        return None;
    };

    if raw_bytes.is_empty()
        || raw_bytes.len() > MAX_REMOTE_MEDIA_BYTES
        || mime_hint
            .as_deref()
            .is_some_and(|m| m.starts_with("text/") || m.starts_with("application/json"))
    {
        return None;
    }
    let (raw_bytes, mime_hint, verified) = if crate::worker::team_media::is_personal_upscale(task) {
        let (bytes, mime, info) =
            crate::worker::team_media::finish_upscale(db, storage, task, &out.kind, raw_bytes)
                .await?;
        (bytes, Some(mime), Some(info))
    } else {
        (raw_bytes, mime_hint, None)
    };
    let resource_id = Uuid::new_v4().to_string();
    let default_mime = if out.kind == "video" {
        "video/mp4"
    } else if out.kind == "audio" {
        "audio/mpeg"
    } else {
        "image/png"
    };
    let mime = mime_hint.as_deref().unwrap_or(default_mime);

    let Ok(stored) = storage
        .put_bytes(user_id, &resource_id, None, Some(mime), &raw_bytes)
        .await
    else {
        tracing::warn!("failed to store materialized media bytes");
        return None;
    };

    drop(raw_bytes);
    let (width, height, duration_ms) = if let Some(info) = verified {
        (
            i64::from(info.width),
            i64::from(info.height),
            info.duration_ms,
        )
    } else if out.width > 0 && out.height > 0 {
        (out.width, out.height, out.duration_ms)
    } else {
        match probe::probe_local(&stored.absolute_path).await {
            Ok(meta) => (meta.width as i64, meta.height as i64, meta.duration_ms),
            Err(_) => (out.width, out.height, out.duration_ms),
        }
    };

    let kind = if out.kind.trim().is_empty() {
        stored.kind.clone()
    } else {
        out.kind.clone()
    };

    let Ok(cfg) = r2::load_config(db.data_dir()) else {
        let _ = storage.delete_object(&stored.object_key).await;
        return None;
    };
    let (provider, key, url, endpoint, bucket) = if cfg.enabled {
        let key = format!("beeftv/resources/{user_id}/{}", stored.object_key);
        let uploaded = r2::upload_stored(http_client, &cfg, &key, &stored).await;
        let _ = storage.delete_object(&stored.object_key).await;
        let (_, url) = uploaded.ok()?;
        ("s3", key, url, cfg.endpoint.as_str(), cfg.bucket.as_str())
    } else {
        ("local", stored.object_key.clone(), String::new(), "", "")
    };
    let row = repo::create_stored_resource(
        db.pool(),
        user_id,
        CreateResourceInput {
            id: Some(resource_id),
            kind,
            provider: provider.to_owned(),
            object_key: key.clone(),
            public_url: url,
            mime_type: stored.mime_type,
            size: stored.size,
            width,
            height,
            duration_ms,
            etag: stored.etag,
        },
        endpoint,
        bucket,
    )
    .await;
    let Ok(row) = row else {
        if cfg.enabled {
            let _ = r2::delete_object(http_client, &cfg, &key).await;
        } else {
            let _ = storage.delete_object(&key).await;
        }
        return None;
    };
    Some(DeliveredItem {
        resource_id: row.id,
        kind: row.kind,
        url: row.public_url,
        mime_type: row.mime_type,
        width: row.width,
        height: row.height,
        duration_ms: row.duration_ms,
    })
}

pub(crate) async fn deliver_task_bindings(
    db: &Database,
    task: &TaskRow,
    text_output: Option<&str>,
    items: &[DeliveredItem],
) -> bool {
    let Ok(bindings) = repo::list_task_bindings_by_task(db.pool(), &task.user_id, &task.id).await
    else {
        return false;
    };
    let primary_resource_id = items.first().map(|i| i.resource_id.as_str()).unwrap_or("");
    let mut delivery_value = json!({
        "taskId": task.id, "taskType": task.task_type,
        "status": "succeeded",
        "text": text_output.unwrap_or(""),
        "resourceId": primary_resource_id,
        "url": items.first().map(|i| i.url.as_str()).unwrap_or(""),
        "outputs": items,
    });

    if crate::worker::team_media::is_personal_upscale(task) {
        let Ok(input) = serde_json::from_str::<Value>(&task.input_json) else {
            return false;
        };
        delivery_value["taskClientOperationId"] = json!(task.client_operation_id);
        delivery_value["sourceResourceId"] = input["upscale"]["resourceId"].clone();
    }
    let mut complete = true;
    for binding in bindings {
        if binding.status == "delivered" {
            continue;
        }
        let result = if binding.target_type == "canvas_node"
            && !binding.canvas_project_id.trim().is_empty()
            && !binding.node_id.trim().is_empty()
        {
            deliver_to_canvas_node(
                db,
                task,
                &binding.canvas_project_id,
                &binding.node_id,
                &binding.target_field,
                &delivery_value,
            )
            .await
        } else {
            Err("任务绑定目标不可用".to_string())
        };
        match result {
            Ok(()) => {
                complete &= matches!(
                    repo::mark_task_binding_delivered(
                        db.pool(),
                        &binding.id,
                        primary_resource_id,
                        ""
                    )
                    .await,
                    Ok(true)
                );
            }
            Err(msg) => {
                complete = false;
                let _ = repo::mark_task_binding_failed(db.pool(), &binding.id, &msg).await;
            }
        }
    }
    complete
}

async fn deliver_to_canvas_node(
    db: &Database,
    task: &TaskRow,
    canvas_project_id: &str,
    node_id: &str,
    target_field: &str,
    delivery_value: &Value,
) -> Result<(), String> {
    let user_id = &task.user_id;
    for _attempt in 0..3 {
        let canvas = repo::get_canvas_project(db.pool(), user_id, canvas_project_id)
            .await
            .map_err(|e| format!("读取画布工程失败: {e}"))?
            .ok_or_else(|| "目标画布工程不存在".to_string())?;

        let updated_payload = apply_delivery_to_canvas_json(
            &canvas.payload_json,
            node_id,
            target_field,
            delivery_value,
        )?;

        if updated_payload == canvas.payload_json {
            return Ok(());
        }
        match repo::apply_task_delivery(
            db.pool(),
            task,
            canvas_project_id,
            canvas.revision,
            &updated_payload,
        )
        .await
        {
            Ok(true) => return Ok(()),
            Ok(false) => continue,
            Err(_) => return Err("写回画布工程失败".into()),
        }
    }

    Err("画布版本、项目归属或任务状态已变化，未写回结果".to_string())
}

pub fn apply_delivery_to_canvas_json(
    payload_json: &str,
    node_id: &str,
    target_field: &str,
    delivery_value: &Value,
) -> Result<String, String> {
    let mut root: Value =
        serde_json::from_str(payload_json).unwrap_or_else(|_| json!({ "nodes": [] }));
    let nodes = root
        .as_object_mut()
        .ok_or_else(|| "画布 payload_json 顶层必须为对象".to_string())?
        .entry("nodes")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| "画布 nodes 字段必须为数组".to_string())?;

    let field_name = if target_field.trim().is_empty() {
        "result"
    } else {
        target_field.trim()
    };

    let mut matched = false;
    for node in nodes.iter_mut() {
        if node.get("id").and_then(|v| v.as_str()) == Some(node_id) {
            let target_changed = delivery_value["taskClientOperationId"]
                .as_str()
                .is_some_and(|operation| {
                    let source = delivery_value["sourceResourceId"]
                        .as_str()
                        .unwrap_or_default();
                    let kind = delivery_value["outputs"][0]["kind"]
                        .as_str()
                        .unwrap_or_default();
                    !crate::worker::team_media::upscale_target_matches(
                        node, kind, operation, source,
                    )
                });
            let obj = node
                .as_object_mut()
                .ok_or_else(|| "画布节点格式无效".to_string())?;
            let task_id = delivery_value["taskId"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "缺少任务编号".to_string())?;
            let meta = obj
                .entry("metadata")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| "画布节点 metadata 格式无效".to_string())?;
            if meta
                .get("taskId")
                .and_then(Value::as_str)
                .is_some_and(|current| !current.is_empty() && current != task_id)
            {
                return Err("节点已关联其他生成任务".into());
            }
            let effect_key = format!("attach-node:{task_id}:{node_id}:0");
            if node_has_effect_key(meta, &effect_key) {
                return Ok(payload_json.to_owned());
            }
            if target_changed {
                return Err("原超分输出节点已变化，已保留结果，未覆盖当前内容".into());
            }
            let primary = &delivery_value["outputs"][0];
            let rid = delivery_value["resourceId"].as_str().unwrap_or("");
            let task_type = delivery_value["taskType"].as_str().unwrap_or("");
            let resolved = if rid.is_empty() {
                ResolvedBindOutput {
                    media_type: "text".into(),
                    content: delivery_value["text"].as_str().unwrap_or("").into(),
                    ..Default::default()
                }
            } else {
                ResolvedBindOutput {
                    media_type: primary["kind"].as_str().unwrap_or("").to_owned(),
                    resource_id: rid.to_owned(),
                    storage_key: format!("resource:{rid}"),
                    content: if task_type.starts_with("team_") {
                        format!("/api/team/resources/{rid}/file")
                    } else {
                        format!("/api/resources/{rid}/file")
                    },
                    mime_type: primary["mimeType"].as_str().unwrap_or("").into(),
                    width: primary["width"].as_i64().unwrap_or(0),
                    height: primary["height"].as_i64().unwrap_or(0),
                    duration_ms: primary["durationMs"].as_i64().unwrap_or(0),
                    ..Default::default()
                }
            };
            apply_generation_bind_metadata(meta, task_id, task_type, &resolved, &effect_key);
            let data = obj
                .entry("data")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| "画布节点 data 字段格式无效".to_string())?;

            data.insert(field_name.to_string(), delivery_value.clone());
            data.insert("taskStatus".to_string(), json!("succeeded"));
            if let Some(url) = delivery_value
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                data.insert("mediaUrl".to_string(), json!(url));
            }
            if let Some(res_id) = delivery_value
                .get("resourceId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                data.insert("resourceId".to_string(), json!(res_id));
            }
            matched = true;
            break;
        }
    }

    if !matched {
        return Err(format!("画布中未找到节点 {node_id}"));
    }

    serde_json::to_string(&root).map_err(|e| format!("序列化画布 JSON 失败: {e}"))
}

fn decode_base64_payload(raw: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let stripped = match raw.trim().split_once(",") {
        Some((prefix, data)) if prefix.starts_with("data:") => data.trim(),
        _ => raw.trim(),
    };
    base64::engine::general_purpose::STANDARD
        .decode(stripped)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(stripped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_delivery_into_target_canvas_node() {
        let initial = r#"{"nodes":[{"id":"node-1","type":"image","data":{"prompt":"雨夜"}}]}"#;
        let updated = apply_delivery_to_canvas_json(
            initial,
            "node-1",
            "result",
            &json!({
                "taskId": "task-9",
                "status": "succeeded",
                "resourceId": "res-7",
                "url": "/api/resources/res-7/content"
            }),
        )
        .unwrap();

        let parsed: Value = serde_json::from_str(&updated).unwrap();
        let data = &parsed["nodes"][0]["data"];
        assert_eq!(data["taskStatus"], "succeeded");
        assert_eq!(data["resourceId"], "res-7");
        assert_eq!(data["mediaUrl"], "/api/resources/res-7/content");
        assert_eq!(data["result"]["taskId"], "task-9");
    }
}
