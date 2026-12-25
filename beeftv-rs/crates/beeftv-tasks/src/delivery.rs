//! 任务结果物化与画布节点自动交付（对应原 `taskdelivery` / `taskbinding`）。
//!
//! 职责：
//! 1. `b64_json` 与远程媒体 `url` 均统一经 `SafeHttpClient` 安全下载并原子落盘到 `LocalResourceStore`
//!    （单文件上限 256 MiB），保证 `resources` 行始终持有有效本地 `object_key`，避免临时链接过期与读取报错
//! 2. 根据 `task_bindings` 将结果通过乐观锁写回对应画布节点（遇并发冲突最多重试 3 次）

use base64::Engine as _;
use beeftv_db::{
    models::TaskRow,
    repo::{self, CreateResourceInput},
    Database, DbError,
};
use beeftv_media::{probe, r2, storage::LocalResourceStore};
use beeftv_providers::client::SafeHttpClient;
use beeftv_providers::plugin_runtime::MediaOutput;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

const MAX_REMOTE_MEDIA_BYTES: usize = 256 * 1024 * 1024;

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

/// 将上游媒体输出物化为本地工作区 `resources` 记录（base64 解码落盘，远程 URL 安全下载落盘）。
pub async fn materialize_media_outputs(
    db: &Database,
    storage: &LocalResourceStore,
    http_client: &SafeHttpClient,
    user_id: &str,
    outputs: &[MediaOutput],
) -> Vec<DeliveredItem> {
    let mut delivered = Vec::with_capacity(outputs.len());

    for out in outputs {
        let (raw_bytes, mime_hint) = if !out.b64_json.trim().is_empty() {
            let Ok(bytes) = decode_base64_payload(&out.b64_json) else {
                tracing::warn!("failed to decode b64_json media output");
                continue;
            };
            (bytes, Some(out.mime_type.as_str()).filter(|s| !s.trim().is_empty()).map(ToString::to_string))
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
                Err(err) => {
                    tracing::warn!(%err, "failed to download remote media output for local persistence");
                    continue;
                }
            }
        } else {
            continue;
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
            continue;
        };

        let (width, height, duration_ms) = if out.width > 0 && out.height > 0 {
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

        let r2_offload = match r2::load_config(db.data_dir()) {
            Ok(cfg) if cfg.enabled => {
                let r2_key = format!("beeftv/resources/{user_id}/{}", stored.object_key);
                match r2::upload_bytes(http_client, &cfg, &r2_key, raw_bytes.clone(), &stored.mime_type).await {
                    Ok((_, pub_url)) => {
                        let _ = storage.delete_object(&stored.object_key).await;
                        let url = if pub_url.is_empty() {
                            format!("/api/resources/{resource_id}/content")
                        } else {
                            pub_url
                        };
                        Some((cfg.endpoint, cfg.bucket, r2_key, url))
                    }
                    Err(err) => {
                        tracing::warn!(%err, "failed to offload generated media to R2; keeping local file");
                        None
                    }
                }
            }
            _ => None,
        };

        let (provider, object_key, public_url) = match &r2_offload {
            Some((_, _, r2_key, pub_url)) => ("s3".to_string(), r2_key.clone(), pub_url.clone()),
            None => ("local".to_string(), stored.object_key.clone(), String::new()),
        };

        if let Ok(row) = repo::create_resource(
            db.pool(),
            user_id,
            CreateResourceInput {
                id: Some(resource_id.clone()),
                kind,
                provider,
                object_key,
                public_url,
                mime_type: stored.mime_type,
                size: stored.size,
                width,
                height,
                duration_ms,
                etag: stored.etag,
            },
        )
        .await
        {
            let row = if let Some((endpoint, bucket, r2_key, pub_url)) = r2_offload {
                repo::update_resource_storage(
                    db.pool(),
                    user_id,
                    &resource_id,
                    "s3",
                    &endpoint,
                    &bucket,
                    &r2_key,
                    &pub_url,
                )
                .await
                .ok()
                .flatten()
                .unwrap_or(row)
            } else {
                row
            };
            delivered.push(DeliveredItem {
                resource_id: row.id,
                kind: row.kind,
                url: row.public_url,
                mime_type: row.mime_type,
                width: row.width,
                height: row.height,
                duration_ms: row.duration_ms,
            });
        }
    }

    delivered
}

pub async fn deliver_task_bindings(
    db: &Database,
    task: &TaskRow,
    text_output: Option<&str>,
    items: &[DeliveredItem],
) {
    let Ok(bindings) = repo::list_task_bindings_by_task(db.pool(), &task.user_id, &task.id).await
    else {
        return;
    };

    let primary_resource_id = items
        .first()
        .map(|i| i.resource_id.as_str())
        .unwrap_or("");
    let primary_url = items.first().map(|i| i.url.as_str()).unwrap_or("");

    let delivery_value = json!({
        "taskId": task.id,
        "status": "succeeded",
        "text": text_output.unwrap_or(""),
        "resourceId": primary_resource_id,
        "url": primary_url,
        "outputs": items,
    });

    for binding in bindings {
        if binding.status != "pending" {
            continue;
        }

        if binding.target_type == "canvas_node"
            && !binding.canvas_project_id.trim().is_empty()
            && !binding.node_id.trim().is_empty()
        {
            match deliver_to_canvas_node(
                db,
                &task.user_id,
                &binding.canvas_project_id,
                &binding.node_id,
                &binding.target_field,
                &delivery_value,
            )
            .await
            {
                Ok(()) => {
                    let _ = repo::mark_task_binding_delivered(
                        db.pool(),
                        &binding.id,
                        primary_resource_id,
                        "",
                    )
                    .await;
                }
                Err(err_msg) => {
                    tracing::warn!(
                        binding_id = %binding.id,
                        canvas_id = %binding.canvas_project_id,
                        node_id = %binding.node_id,
                        error = %err_msg,
                        "failed to deliver task result to canvas node"
                    );
                    let _ = repo::mark_task_binding_failed(db.pool(), &binding.id, &err_msg).await;
                }
            }
        } else {
            let _ = repo::mark_task_binding_delivered(
                db.pool(),
                &binding.id,
                primary_resource_id,
                "",
            )
            .await;
        }
    }
}

async fn deliver_to_canvas_node(
    db: &Database,
    user_id: &str,
    canvas_project_id: &str,
    node_id: &str,
    target_field: &str,
    delivery_value: &Value,
) -> Result<(), String> {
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

        match repo::update_canvas_project(
            db.pool(),
            user_id,
            canvas_project_id,
            None,
            Some(updated_payload),
            Some(canvas.revision),
        )
        .await
        {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => return Err("目标画布工程已被删除".to_string()),
            Err(DbError::RevisionConflict { .. }) => continue,
            Err(e) => return Err(format!("写回画布工程失败: {e}")),
        }
    }

    Err("画布并发写入冲突，重试后仍失败".to_string())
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
            let obj = node
                .as_object_mut()
                .ok_or_else(|| "画布节点格式无效".to_string())?;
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
