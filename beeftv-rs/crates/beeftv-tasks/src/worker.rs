//! Tokio 后台任务 Worker 池与执行状态机（对应原 `backend/internal/task`）。
//!
//! 关键可靠性修复：
//! - `tokio::select!` 包裹上游流式请求，取消信号可立即中断阻塞中的 HTTP 连接
//! - 严格检查 `complete_task_succeeded` / `complete_task_failed` 返回值：任务已被取消时绝不回填画布或广播成功
//! - 文本增量事件同步写入 `task_text_delta` 表支持进程重启后断线续传
//! - `mock` 视频任务同样落盘本地占位文件，保证 `resources` 始终拥有有效 `object_key`

use crate::delivery::{deliver_task_bindings, materialize_media_outputs, DeliveredItem};
use crate::text_replay::TextReplayHub;
use base64::Engine as _;
use beeftv_core::crypto;
use beeftv_db::{models::TaskRow, repo, Database};
use beeftv_media::{r2, storage::LocalResourceStore};
use beeftv_providers::client::{
    stream_openai_chat_completions, ChatMessage, ProviderClientError, SafeHttpClient,
    TextGenerationRequest,
};
use beeftv_providers::media_protocol::{
    execute_media_generation, MediaGenerateRequest, MediaProtocolError,
};
use beeftv_providers::plugin_runtime::{MediaOutput, PluginRegistry};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Notify, RwLock, Semaphore};

const MAX_INTERRUPTED_ATTEMPTS: i64 = 3;

const MOCK_PNG_1X1_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
// 最小 ftyp mp4 头部字节（仅用于本地 mock 视频资源落盘）
const MOCK_MP4_PLACEHOLDER: &[u8] = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";

#[derive(Clone)]
pub struct TaskWorkerHandle {
    notify: Arc<Notify>,
    cancellations: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl TaskWorkerHandle {
    pub fn notify(&self) {
        self.notify.notify_one();
    }

    pub async fn cancel(&self, task_id: &str) {
        let guard = self.cancellations.read().await;
        if let Some(tx) = guard.get(task_id) {
            let _ = tx.send(true);
        }
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.notify.notify_waiters();
    }
}

pub fn spawn_task_worker(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    concurrency: usize,
) -> TaskWorkerHandle {
    let notify = Arc::new(Notify::new());
    let cancellations: Arc<RwLock<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let handle = TaskWorkerHandle {
        notify: Arc::clone(&notify),
        cancellations: Arc::clone(&cancellations),
        shutdown_tx,
    };

    let sem = Arc::new(Semaphore::new(concurrency.max(1)));

    tokio::spawn(async move {
        if let Ok(requeued) = repo::requeue_interrupted_tasks(db.pool(), MAX_INTERRUPTED_ATTEMPTS).await
            && requeued > 0
        {
            tracing::info!(requeued, "requeued interrupted running tasks on startup");
        }

        let http_client = match SafeHttpClient::from_env() {
            Ok(c) => Arc::new(c),
            Err(err) => {
                tracing::error!(%err, "failed to initialize safe outbound http client");
                return;
            }
        };

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                break;
            };

            match repo::claim_next_queued_task(db.pool()).await {
                Ok(Some(task)) => {
                    let db_clone = db.clone();
                    let replay_clone = text_replay.clone();
                    let storage_clone = storage.clone();
                    let registry_clone = plugin_registry.clone();
                    let client_clone = Arc::clone(&http_client);
                    let cancel_map = Arc::clone(&cancellations);

                    tokio::spawn(async move {
                        let _permit = permit;
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        {
                            let mut guard = cancel_map.write().await;
                            guard.insert(task.id.clone(), cancel_tx);
                        }

                        execute_task(
                            db_clone,
                            replay_clone,
                            storage_clone,
                            registry_clone,
                            client_clone,
                            task.clone(),
                            cancel_rx,
                        )
                        .await;

                        let mut guard = cancel_map.write().await;
                        guard.remove(&task.id);
                    });
                }
                Ok(None) => {
                    drop(permit);
                    tokio::select! {
                        _ = notify.notified() => {}
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown_rx.changed() => {}
                    }
                }
                Err(err) => {
                    drop(permit);
                    tracing::error!(%err, "failed to claim queued task");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown_rx.changed() => {}
                    }
                }
            }
        }
    });

    handle
}

enum TaskOutcome {
    Text(String),
    Media {
        provider_request_id: String,
        items: Vec<DeliveredItem>,
    },
}

enum TaskRunError {
    Cancelled,
    Failed { code: String, message: String },
}

struct ResolvedTaskProvider {
    provider_label: String,
    base_url: String,
    api_key: String,
    secret_key: String,
    model: String,
    plugin_id: Option<String>,
    extra_headers: Vec<(String, String)>,
}

fn normalize_task_mode(task_type: &str, input_val: &Value) -> String {
    if let Some(m) = input_val
        .get("mode")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "text" | "image" | "video" | "audio"))
    {
        return m;
    }
    let lower = task_type.trim().to_ascii_lowercase();
    let stripped = lower.strip_prefix("canvas_").unwrap_or(&lower);
    if matches!(stripped, "video" | "image" | "audio" | "text") {
        return stripped.to_string();
    }
    if stripped.contains("video") {
        "video".to_string()
    } else if stripped.contains("image") {
        "image".to_string()
    } else if stripped.contains("audio") {
        "audio".to_string()
    } else {
        "text".to_string()
    }
}

fn split_channel_and_model(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim();
    if let Some((ch, model)) = trimmed.split_once("::") {
        let ch_trim = ch.trim();
        let m_trim = model.trim();
        (
            (!ch_trim.is_empty()).then(|| ch_trim.to_string()),
            m_trim.to_string(),
        )
    } else {
        (None, trimmed.to_string())
    }
}

fn extract_headers_list(val: Option<&Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !name.is_empty() && !value.is_empty() {
            out.push((name.to_string(), value.to_string()));
        }
    }
    out
}

fn decrypt_optional_field(
    db: &Database,
    obj: Option<&serde_json::Map<String, Value>>,
    encrypted_key: &str,
    plain_key: &str,
) -> Result<String, TaskRunError> {
    if let Some(enc) = obj
        .and_then(|o| o.get(encrypted_key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return crypto::decrypt(db.data_dir(), enc).map_err(|_| TaskRunError::Failed {
            code: "KEY_DECRYPT_FAILED".to_string(),
            message: "工作区渠道密钥解密失败，请检查 .settings-key".to_string(),
        });
    }
    if let Some(plain) = obj
        .and_then(|o| o.get(plain_key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(plain.to_string());
    }
    Ok(String::new())
}

fn load_saved_channels(db: &Database) -> Vec<Value> {
    let path = db.data_dir().join("model-config.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    val.pointer("/config/channels")
        .or_else(|| val.get("channels"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn find_saved_channel<'a>(
    channels: &'a [Value],
    channel_id: Option<&str>,
    model_name: &str,
) -> Option<&'a Value> {
    if let Some(cid) = channel_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = channels
            .iter()
            .find(|ch| ch.get("id").and_then(Value::as_str) == Some(cid))
    {
        return Some(found);
    }
    if !model_name.trim().is_empty() {
        let target = model_name.trim();
        return channels.iter().find(|ch| {
            let enabled = ch.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if !enabled {
                return false;
            }
            ch.get("models")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|m| m.as_str() == Some(target)))
        });
    }
    None
}

async fn resolve_task_provider(
    db: &Database,
    task: &TaskRow,
    input_val: &Value,
    _kind: &str,
) -> Result<Option<ResolvedTaskProvider>, TaskRunError> {
    let cfg_obj = input_val.get("config").and_then(Value::as_object);
    let raw_model_from_cfg = cfg_obj
        .and_then(|c| c.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (ch_from_task_model, clean_task_model) = split_channel_and_model(&task.model);
    let (ch_from_cfg_model, clean_cfg_model) = split_channel_and_model(raw_model_from_cfg);

    let clean_model = if !clean_cfg_model.is_empty() {
        clean_cfg_model
    } else {
        clean_task_model
    };
    let explicit_channel_id = cfg_obj
        .and_then(|c| c.get("channelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(ch_from_cfg_model)
        .or(ch_from_task_model);

    let saved_channels = load_saved_channels(db);
    let saved_ch = find_saved_channel(
        &saved_channels,
        explicit_channel_id.as_deref(),
        &clean_model,
    );
    let saved_obj = saved_ch.and_then(Value::as_object);

    let base_url = cfg_obj
        .and_then(|c| c.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            saved_obj
                .and_then(|c| c.get("baseUrl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_string();

    if !base_url.is_empty() {
        let mut api_key = decrypt_optional_field(db, cfg_obj, "apiKeyEncrypted", "apiKey")?;
        if api_key.is_empty() {
            api_key = decrypt_optional_field(db, saved_obj, "apiKeyEncrypted", "apiKey")?;
        }
        let mut secret_key =
            decrypt_optional_field(db, cfg_obj, "secretKeyEncrypted", "secretKey")?;
        if secret_key.is_empty() {
            secret_key = decrypt_optional_field(db, saved_obj, "secretKeyEncrypted", "secretKey")?;
        }

        let mut extra_headers = extract_headers_list(cfg_obj.and_then(|c| c.get("headers")));
        if extra_headers.is_empty() {
            extra_headers = extract_headers_list(saved_obj.and_then(|c| c.get("headers")));
        }

        let profile_protocol = saved_obj
            .and_then(|c| c.get("modelProfiles"))
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|p| p.get("model").and_then(Value::as_str) == Some(clean_model.as_str()))
            })
            .and_then(|p| p.get("protocol"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let plugin_id = input_val
            .get("pluginId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cfg_obj
                    .and_then(|c| c.get("interfaceType"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or(profile_protocol)
            .or_else(|| {
                saved_obj
                    .and_then(|c| c.get("interfaceType"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToOwned::to_owned);

        let provider_label = explicit_channel_id
            .or_else(|| {
                saved_obj
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| task.provider.clone());

        return Ok(Some(ResolvedTaskProvider {
            provider_label,
            base_url,
            api_key,
            secret_key,
            model: clean_model,
            plugin_id,
            extra_headers,
        }));
    }

    let provider_lower = task.provider.trim().to_ascii_lowercase();
    if provider_lower.is_empty() || provider_lower == "mock" {
        return Ok(None);
    }

    let setting = repo::find_provider_setting_by_provider(db.pool(), &task.user_id, &task.provider)
        .await
        .map_err(|e| TaskRunError::Failed {
            code: "DB_ERROR".to_string(),
            message: format!("读取渠道配置失败: {e}"),
        })?
        .ok_or_else(|| TaskRunError::Failed {
            code: "PROVIDER_NOT_CONFIGURED".to_string(),
            message: format!("未找到已启用的模型渠道配置: {}", task.provider),
        })?;

    let api_key = if setting.api_key_encrypted.is_empty() {
        String::new()
    } else {
        crypto::decrypt(db.data_dir(), &setting.api_key_encrypted).map_err(|_| {
            TaskRunError::Failed {
                code: "KEY_DECRYPT_FAILED".to_string(),
                message: "工作区渠道密钥解密失败，请检查 .settings-key".to_string(),
            }
        })?
    };

    let secret_key = if setting.secret_key_encrypted.is_empty() {
        String::new()
    } else {
        crypto::decrypt(db.data_dir(), &setting.secret_key_encrypted).map_err(|_| {
            TaskRunError::Failed {
                code: "KEY_DECRYPT_FAILED".to_string(),
                message: "工作区渠道 SecretKey 解密失败，请检查 .settings-key".to_string(),
            }
        })?
    };

    let model = if !clean_model.is_empty() {
        clean_model
    } else {
        setting.default_model.trim().to_string()
    };

    let extra_val: Value = serde_json::from_str(&setting.extra_json).unwrap_or_else(|_| json!({}));
    let plugin_id = input_val
        .get("pluginId")
        .and_then(Value::as_str)
        .or_else(|| extra_val.get("pluginId").and_then(Value::as_str))
        .map(ToOwned::to_owned);

    Ok(Some(ResolvedTaskProvider {
        provider_label: task.provider.clone(),
        base_url: setting.base_url,
        api_key,
        secret_key,
        model,
        plugin_id,
        extra_headers: Vec::new(),
    }))
}

async fn hydrate_reference_media_urls(
    db: &Database,
    storage: &LocalResourceStore,
    user_id: &str,
    input_val: &mut Value,
) {
    let r2_cfg = r2::load_config(db.data_dir()).ok().filter(|c| c.enabled);
    for key in ["referenceImages", "referenceVideos", "referenceAudios"] {
        let Some(items) = input_val.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items.iter_mut() {
            if let Some(existing_url) = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| {
                    u.starts_with("http://")
                        || u.starts_with("https://")
                        || u.starts_with("data:")
                })
                .map(ToOwned::to_owned)
            {
                if let Some(obj) = item.as_object_mut() {
                    let needs_value = obj
                        .get("value")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty());
                    if needs_value {
                        obj.insert("value".to_string(), json!(existing_url));
                    }
                }
                continue;
            }
            let Some(storage_key) = item
                .get("storageKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            else {
                continue;
            };
            let resource_id = storage_key.strip_prefix("resource:").unwrap_or(&storage_key);
            let Ok(Some(res)) = repo::get_resource(db.pool(), user_id, resource_id).await else {
                continue;
            };
            let resolved_url = if res.provider == "s3" {
                if !res.public_url.trim().is_empty() && res.public_url.starts_with("http") {
                    Some(res.public_url.clone())
                } else if let Some(ref cfg) = r2_cfg {
                    r2::resolve_read_url(cfg, &res.object_key).ok()
                } else {
                    None
                }
            } else {
                storage.read_bytes(&res.object_key).await.ok().map(|bytes| {
                    let mime = if res.mime_type.trim().is_empty() {
                        "application/octet-stream"
                    } else {
                        res.mime_type.trim()
                    };
                    format!(
                        "data:{mime};base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(&bytes)
                    )
                })
            };
            if let Some(u) = resolved_url
                && let Some(obj) = item.as_object_mut()
            {
                obj.insert("url".to_string(), json!(u));
                obj.insert("value".to_string(), json!(u));
            }
        }
    }
}

async fn execute_task(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    http_client: Arc<SafeHttpClient>,
    task: TaskRow,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut input_val: Value = serde_json::from_str(&task.input_json).unwrap_or_else(|_| json!({}));
    let kind_lower = normalize_task_mode(&task.task_type, &input_val);
    let is_media = matches!(kind_lower.as_str(), "image" | "video" | "audio");

    let resolved = resolve_task_provider(&db, &task, &input_val, &kind_lower).await;
    let outcome = match resolved {
        Err(err) => Err(err),
        Ok(Some(provider)) if is_media => {
            hydrate_reference_media_urls(&db, &storage, &task.user_id, &mut input_val).await;
            run_provider_media_task(
                &db,
                &storage,
                &plugin_registry,
                &http_client,
                &task,
                &kind_lower,
                provider,
                input_val,
                &mut cancel_rx,
            )
            .await
        }
        Ok(None) if is_media => {
            run_mock_media_task(&db, &storage, &http_client, &task, &kind_lower, &mut cancel_rx)
                .await
        }
        Ok(Some(provider)) => {
            run_provider_text_task(
                &db,
                &text_replay,
                &http_client,
                &task,
                provider,
                &mut cancel_rx,
            )
            .await
            .map(TaskOutcome::Text)
        }
        Ok(None) => run_mock_text_task(&db, &text_replay, &task, &mut cancel_rx)
            .await
            .map(TaskOutcome::Text),
    };

    match outcome {
        Ok(TaskOutcome::Text(full_text)) => {
            let result_json = json!({
                "mode": "text",
                "text": full_text,
                "provider": task.provider,
                "model": task.model,
            })
            .to_string();
            let updated = repo::complete_task_succeeded(db.pool(), &task.id, &result_json, &full_text)
                .await
                .unwrap_or(false);
            if updated {
                deliver_task_bindings(&db, &task, Some(&full_text), &[]).await;
                text_replay
                    .close(&task.id, json!({ "status": "succeeded" }).to_string())
                    .await;
            } else {
                text_replay
                    .close(&task.id, json!({ "status": "cancelled" }).to_string())
                    .await;
            }
        }
        Ok(TaskOutcome::Media {
            provider_request_id,
            items,
        }) => {
            if items.is_empty() {
                let message = "任务已结束，但未能下载或保存可用媒体文件".to_string();
                let updated =
                    repo::complete_task_failed(db.pool(), &task.id, &message, "MEDIA_OUTPUT_EMPTY")
                        .await
                        .unwrap_or(false);
                let status = if updated { "failed" } else { "cancelled" };
                text_replay
                    .close(
                        &task.id,
                        json!({ "status": status, "errorCode": "MEDIA_OUTPUT_EMPTY", "error": message })
                            .to_string(),
                    )
                    .await;
                return;
            }
            let mut result_obj = json!({
                "mode": kind_lower,
                "provider": task.provider,
                "model": task.model,
                "providerRequestId": provider_request_id,
                "outputs": items,
            });
            if let Some(map) = result_obj.as_object_mut() {
                let first = &items[0];
                let first_key = format!("resource:{}", first.resource_id);
                if kind_lower == "video" {
                    map.insert(
                        "video".to_string(),
                        json!({
                            "storageKey": first_key,
                            "url": first.url,
                            "dataUrl": "",
                            "mimeType": first.mime_type,
                            "width": first.width,
                            "height": first.height,
                            "durationMs": first.duration_ms
                        }),
                    );
                } else if kind_lower == "audio" {
                    map.insert(
                        "audio".to_string(),
                        json!({
                            "storageKey": first_key,
                            "url": first.url,
                            "dataUrl": "",
                            "mimeType": first.mime_type,
                            "durationMs": first.duration_ms
                        }),
                    );
                } else {
                    let images: Vec<Value> = items
                        .iter()
                        .map(|i| {
                            json!({
                                "storageKey": format!("resource:{}", i.resource_id),
                                "url": i.url,
                                "dataUrl": "",
                                "mimeType": i.mime_type,
                                "width": i.width,
                                "height": i.height
                            })
                        })
                        .collect();
                    map.insert("images".to_string(), Value::Array(images));
                }
            }
            let result_json = result_obj.to_string();
            let updated = repo::complete_task_succeeded(db.pool(), &task.id, &result_json, "")
                .await
                .unwrap_or(false);
            if updated {
                deliver_task_bindings(&db, &task, None, &items).await;
                text_replay
                    .close(&task.id, json!({ "status": "succeeded" }).to_string())
                    .await;
            } else {
                text_replay
                    .close(&task.id, json!({ "status": "cancelled" }).to_string())
                    .await;
            }
        }
        Err(TaskRunError::Cancelled) => {
            let _ = repo::cancel_task(db.pool(), &task.user_id, &task.id).await;
            text_replay
                .close(&task.id, json!({ "status": "cancelled" }).to_string())
                .await;
        }
        Err(TaskRunError::Failed { code, message }) => {
            tracing::warn!(task_id = %task.id, code = %code, "task execution failed");
            let updated = repo::complete_task_failed(db.pool(), &task.id, &message, &code)
                .await
                .unwrap_or(false);
            if updated {
                text_replay
                    .close(
                        &task.id,
                        json!({ "status": "failed", "errorCode": code, "error": message })
                            .to_string(),
                    )
                    .await;
            } else {
                text_replay
                    .close(&task.id, json!({ "status": "cancelled" }).to_string())
                    .await;
            }
        }
    }
}

async fn run_mock_media_task(
    db: &Database,
    storage: &LocalResourceStore,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    kind: &str,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TaskOutcome, TaskRunError> {
    let mock_req_id = format!("mock-{kind}-{}", &task.id[..task.id.len().min(8)]);
    let _ = repo::set_task_provider_request_id(db.pool(), &task.id, &mock_req_id).await;

    for (stage, progress) in [("submitting", 20), ("polling", 60), ("finalizing", 90)] {
        if *cancel_rx.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        let _ = repo::update_task_progress(db.pool(), &task.id, stage, progress, None).await;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(15)) => {}
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(TaskRunError::Cancelled);
                }
            }
        }
    }

    let raw_outputs = if kind == "video" {
        let b64 = base64::engine::general_purpose::STANDARD.encode(MOCK_MP4_PLACEHOLDER);
        vec![MediaOutput {
            kind: "video".to_string(),
            url: String::new(),
            b64_json: b64,
            mime_type: "video/mp4".to_string(),
            width: 1920,
            height: 1080,
            duration_ms: 5000,
        }]
    } else {
        vec![MediaOutput {
            kind: "image".to_string(),
            url: String::new(),
            b64_json: MOCK_PNG_1X1_B64.to_string(),
            mime_type: "image/png".to_string(),
            width: 1,
            height: 1,
            duration_ms: 0,
        }]
    };

    let items =
        materialize_media_outputs(db, storage, http_client, &task.user_id, &raw_outputs).await;
    Ok(TaskOutcome::Media {
        provider_request_id: mock_req_id,
        items,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_provider_media_task(
    db: &Database,
    storage: &LocalResourceStore,
    plugin_registry: &PluginRegistry,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    kind: &str,
    provider: ResolvedTaskProvider,
    input_val: Value,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TaskOutcome, TaskRunError> {
    let plugin_id = match provider.plugin_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("openai-image") if plugin_registry.get("openai-image").is_none() => {
            Some("openai-images".to_string())
        }
        Some(id) => {
            if plugin_registry.get(id).is_none() {
                return Err(TaskRunError::Failed {
                    code: "PLUGIN_NOT_FOUND".to_string(),
                    message: format!("未找到对应的协议插件: {id}（渠道 {}）", provider.provider_label),
                });
            }
            Some(id.to_string())
        }
        None => None,
    };

    let req = MediaGenerateRequest {
        kind: kind.to_string(),
        base_url: provider.base_url,
        api_key: provider.api_key,
        secret_key: provider.secret_key,
        model: provider.model,
        prompt: task.prompt.clone(),
        input: input_val,
        plugin_id,
        extra_headers: provider.extra_headers,
    };

    let db_sub = db.clone();
    let task_id_sub = task.id.clone();
    let db_prog = db.clone();
    let task_id_prog = task.id.clone();

    let gen_result = execute_media_generation(
        http_client,
        plugin_registry,
        &req,
        move |provider_req_id| {
            let db_inner = db_sub.clone();
            let tid = task_id_sub.clone();
            async move {
                let _ = repo::set_task_provider_request_id(db_inner.pool(), &tid, &provider_req_id)
                    .await;
            }
        },
        move |stage, progress| {
            let db_inner = db_prog.clone();
            let tid = task_id_prog.clone();
            async move {
                let _ = repo::update_task_progress(db_inner.pool(), &tid, &stage, progress, None)
                    .await;
            }
        },
        cancel_rx,
    )
    .await;

    match gen_result {
        Ok(res) => {
            let items =
                materialize_media_outputs(db, storage, http_client, &task.user_id, &res.outputs)
                    .await;
            Ok(TaskOutcome::Media {
                provider_request_id: res.provider_request_id,
                items,
            })
        }
        Err(MediaProtocolError::Cancelled) => Err(TaskRunError::Cancelled),
        Err(MediaProtocolError::PollTimeout) => Err(TaskRunError::Failed {
            code: "POLL_TIMEOUT".to_string(),
            message: "上游异步生成轮询超时".to_string(),
        }),
        Err(MediaProtocolError::UpstreamFailed(msg)) => Err(TaskRunError::Failed {
            code: "UPSTREAM_FAILED".to_string(),
            message: msg,
        }),
        Err(err) => Err(TaskRunError::Failed {
            code: "MEDIA_PROTOCOL_ERROR".to_string(),
            message: err.to_string(),
        }),
    }
}

async fn run_mock_text_task(
    db: &Database,
    text_replay: &TextReplayHub,
    task: &TaskRow,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<String, TaskRunError> {
    let prompt_preview: String = task.prompt.trim().chars().take(120).collect();
    let chunks = [
        "【本地模拟流式输出】",
        if prompt_preview.is_empty() {
            "已接收空白提示词任务。"
        } else {
            prompt_preview.as_str()
        },
        "\n分镜草案已生成完毕。",
    ];

    let mut acc = String::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        if *cancel_rx.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        acc.push_str(chunk);
        let payload = json!({ "text": chunk }).to_string();
        let seq = text_replay.append(&task.id, "delta", payload.clone()).await;
        let _ = repo::append_task_text_delta(db.pool(), &task.user_id, &task.id, seq as i64, &payload)
            .await;
        let progress = (((idx + 1) * 90) / chunks.len()) as i64;
        let _ = repo::update_task_progress(db.pool(), &task.id, "streaming", progress, Some(&acc))
            .await;

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(15)) => {}
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(TaskRunError::Cancelled);
                }
            }
        }
    }

    Ok(acc)
}

async fn run_provider_text_task(
    db: &Database,
    text_replay: &TextReplayHub,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    provider: ResolvedTaskProvider,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<String, TaskRunError> {
    if provider.model.trim().is_empty() {
        return Err(TaskRunError::Failed {
            code: "MODEL_REQUIRED".to_string(),
            message: "未指定模型名称且渠道无默认模型".to_string(),
        });
    }

    let (messages, temperature) = build_chat_messages(task);
    let req = TextGenerationRequest {
        base_url: provider.base_url,
        api_key: provider.api_key,
        model: provider.model,
        messages,
        temperature,
    };

    let _ = repo::update_task_progress(db.pool(), &task.id, "streaming", 10, None).await;

    let cancelled_flag = Arc::new(AtomicBool::new(*cancel_rx.borrow()));
    let flag_for_cb = Arc::clone(&cancelled_flag);
    let mut acc = String::new();
    let mut chunk_count: usize = 0;

    let stream_fut = stream_openai_chat_completions(http_client, &req, |delta| {
        let is_cancelled = flag_for_cb.load(Ordering::Relaxed);
        if !is_cancelled {
            acc.push_str(&delta);
            chunk_count += 1;
        }
        let should_flush = chunk_count.is_multiple_of(8);
        let draft_snapshot = if should_flush {
            Some(acc.clone())
        } else {
            None
        };
        let task_id = task.id.clone();
        let user_id = task.user_id.clone();
        let db_ref = db.clone();
        let replay_ref = text_replay.clone();
        async move {
            if is_cancelled {
                return Err(ProviderClientError::Cancelled);
            }
            let payload = json!({ "text": delta }).to_string();
            let seq = replay_ref.append(&task_id, "delta", payload.clone()).await;
            let _ = repo::append_task_text_delta(
                db_ref.pool(),
                &user_id,
                &task_id,
                seq as i64,
                &payload,
            )
            .await;
            if let Some(draft) = draft_snapshot {
                let _ = repo::update_task_progress(
                    db_ref.pool(),
                    &task_id,
                    "streaming",
                    50,
                    Some(&draft),
                )
                .await;
            }
            Ok(())
        }
    });

    // 通过 tokio::select! 立即中断阻塞中的上游流式请求
    let result = tokio::select! {
        res = stream_fut => res,
        _ = cancel_rx.changed() => {
            cancelled_flag.store(true, Ordering::Relaxed);
            return Err(TaskRunError::Cancelled);
        }
    };

    match result {
        Ok(full_text) => Ok(full_text),
        Err(ProviderClientError::Cancelled) => Err(TaskRunError::Cancelled),
        Err(ProviderClientError::UpstreamStatus { status, message }) => Err(TaskRunError::Failed {
            code: format!("UPSTREAM_{status}"),
            message: format!("上游模型接口返回 {status}: {message}"),
        }),
        Err(err) => Err(TaskRunError::Failed {
            code: "PROVIDER_REQUEST_FAILED".to_string(),
            message: err.to_string(),
        }),
    }
}

fn build_chat_messages(task: &TaskRow) -> (Vec<ChatMessage>, Option<f32>) {
    let parsed: Value = serde_json::from_str(&task.input_json).unwrap_or(Value::Null);
    let temperature = parsed
        .get("temperature")
        .and_then(|v| v.as_f64())
        .map(|v| v as f32);

    let mut messages = Vec::new();
    if let Some(sys) = parsed
        .get("systemPrompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        messages.push(ChatMessage {
            role: "system".to_string(),
            content: sys.to_string(),
        });
    }

    if let Some(arr) = parsed.get("messages").and_then(|v| v.as_array()) {
        for item in arr {
            if let (Some(role), Some(content)) = (
                item.get("role").and_then(|v| v.as_str()),
                item.get("content").and_then(|v| v.as_str()),
            ) {
                messages.push(ChatMessage {
                    role: role.to_string(),
                    content: content.to_string(),
                });
            }
        }
    }

    if messages.is_empty() || !messages.iter().any(|m| m.role == "user") {
        messages.push(ChatMessage {
            role: "user".to_string(),
            content: task.prompt.clone(),
        });
    }

    (messages, temperature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beeftv_db::repo::{CreateTaskBindingInput, CreateTaskInput};
    use uuid::Uuid;

    #[tokio::test]
    async fn worker_executes_mock_task_and_emits_persisted_sse_events() {
        let dir = std::env::temp_dir().join(format!("beeftv-worker-text-{}", Uuid::new_v4()));
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

        let hub = TextReplayHub::new();
        let storage = LocalResourceStore::from_data_dir(&dir);
        let handle = spawn_task_worker(
            db.clone(),
            hub.clone(),
            storage,
            PluginRegistry::with_builtins(),
            2,
        );

        let task = repo::create_task(
            db.pool(),
            &ws.id,
            CreateTaskInput {
                project_id: "proj-1".to_string(),
                client_operation_id: Some("op-worker-1".to_string()),
                task_type: "text".to_string(),
                prompt: "写一段雨夜天台对峙台词".to_string(),
                operation: "script_generate".to_string(),
                provider: "mock".to_string(),
                model: "mock-v1".to_string(),
                input_json: "{}".to_string(),
            },
        )
        .await
        .unwrap();

        handle.notify();

        let mut finished = None;
        for _ in 0..40 {
            let latest = repo::get_task(db.pool(), &ws.id, &task.id)
                .await
                .unwrap()
                .unwrap();
            if latest.status == "succeeded" {
                finished = Some(latest);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let finished = finished.expect("mock task should complete quickly");
        assert_eq!(finished.progress, 100);
        assert!(finished.text_draft.contains("雨夜天台对峙"));
        assert_eq!(finished.outcome.unwrap().phase, "completed");

        // 验证已同步持久化到 task_text_delta
        let deltas = repo::list_task_text_deltas_after(db.pool(), &ws.id, &task.id, 0)
            .await
            .unwrap();
        assert!(deltas.len() >= 3);

        let (events, rx) = hub.subscribe(&task.id, 0).await;
        assert!(events.len() >= 4);
        assert_eq!(events.last().unwrap().event, "done");
        assert!(rx.is_none());

        handle.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn worker_delivers_mock_image_and_video_to_local_storage() {
        let dir = std::env::temp_dir().join(format!("beeftv-worker-img-{}", Uuid::new_v4()));
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

        let canvas = repo::create_canvas_project(
            db.pool(),
            &ws.id,
            None,
            "分镜画布".to_string(),
            r#"{"nodes":[{"id":"shot-node-1","type":"image","data":{}}]}"#.to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();

        let hub = TextReplayHub::new();
        let storage = LocalResourceStore::from_data_dir(&dir);
        let handle = spawn_task_worker(
            db.clone(),
            hub,
            storage.clone(),
            PluginRegistry::with_builtins(),
            2,
        );

        let task = repo::create_task(
            db.pool(),
            &ws.id,
            CreateTaskInput {
                project_id: canvas.id.clone(),
                client_operation_id: Some("op-img-1".to_string()),
                task_type: "image".to_string(),
                prompt: "霓虹雨夜特写".to_string(),
                operation: "image_generate".to_string(),
                provider: "mock".to_string(),
                model: "mock-image".to_string(),
                input_json: "{}".to_string(),
            },
        )
        .await
        .unwrap();

        let binding = repo::create_task_binding(
            db.pool(),
            &ws.id,
            CreateTaskBindingInput {
                task_id: task.id.clone(),
                canvas_project_id: canvas.id.clone(),
                node_id: "shot-node-1".to_string(),
                target_type: "canvas_node".to_string(),
                target_field: "result".to_string(),
            },
        )
        .await
        .unwrap();

        let vid_task = repo::create_task(
            db.pool(),
            &ws.id,
            CreateTaskInput {
                project_id: canvas.id.clone(),
                client_operation_id: Some("op-vid-1".to_string()),
                task_type: "video".to_string(),
                prompt: "镜头推进".to_string(),
                operation: "video_generate".to_string(),
                provider: "mock".to_string(),
                model: "mock-video".to_string(),
                input_json: "{}".to_string(),
            },
        )
        .await
        .unwrap();

        handle.notify();

        let mut delivered = false;
        let mut vid_done = false;
        for _ in 0..60 {
            let bindings = repo::list_task_bindings_by_task(db.pool(), &ws.id, &task.id)
                .await
                .unwrap();
            if bindings
                .iter()
                .any(|b| b.id == binding.id && b.status == "delivered")
            {
                delivered = true;
            }
            if let Some(vt) = repo::get_task(db.pool(), &ws.id, &vid_task.id).await.unwrap()
                && vt.status == "succeeded"
            {
                vid_done = true;
            }
            if delivered && vid_done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(delivered, "image task result should be delivered to binding");
        assert!(vid_done, "mock video task should complete with local resource");

        let resources = repo::list_resources(db.pool(), &ws.id, Some("video"), 10)
            .await
            .unwrap();
        assert_eq!(resources.len(), 1);
        assert_eq!(resources[0].provider, "local");
        assert!(!resources[0].object_key.is_empty());
        assert!(storage.read_bytes(&resources[0].object_key).await.is_ok());

        handle.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
