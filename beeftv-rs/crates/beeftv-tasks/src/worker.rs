//! 后台任务队列。只允许新任务提交，已受理原单和未完成交付单独恢复。

mod channel;
mod managed;
pub mod team_media;
pub mod transcription;
mod timeline;
pub use managed::bind_managed_task;
mod cancellation;
#[cfg(test)]
mod fixtures;
mod recovery;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod tests;

use crate::text_replay::TextReplayHub;
use beeftv_db::{Database, models::TaskRow, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_providers::client::{ProviderClientError, SafeHttpClient};
use beeftv_providers::media_protocol::{
    MediaGenerateRequest, MediaGenerationResult, MediaProtocolError, execute_media_generation,
};
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_providers::text_protocol::{TextRequest, TextResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, RwLock, Semaphore, watch};

use channel::{
    ResolvedTaskProvider, hydrate_reference_media_urls, normalize_task_mode, resolve_task_provider,
};

#[derive(Clone)]
pub struct TaskWorkerHandle {
    notify: Arc<Notify>,
    cancellation_notify: Arc<Notify>,
    cancellations: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
    shutdown_tx: watch::Sender<bool>,
    permits: Arc<Semaphore>,
}

impl TaskWorkerHandle {
    /// 不同账号拥有独立队列和取消信号，同一后端进程共用生成并发额度。
    pub fn spawn_peer(
        &self,
        db: Database,
        text_replay: TextReplayHub,
        storage: LocalResourceStore,
        plugin_registry: PluginRegistry,
    ) -> Self {
        spawn_worker(
            db,
            text_replay,
            storage,
            plugin_registry,
            self.permits.clone(),
        )
    }

    pub fn notify(&self) {
        self.notify.notify_one();
    }

    pub async fn cancel(&self, task_id: &str) {
        let guard = self.cancellations.read().await;
        if let Some(tx) = guard.get(task_id) {
            let _ = tx.send(true);
        }
        self.cancellation_notify.notify_one();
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
    spawn_worker(
        db,
        text_replay,
        storage,
        plugin_registry,
        Arc::new(Semaphore::new(concurrency.max(1))),
    )
}

fn spawn_worker(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    permits: Arc<Semaphore>,
) -> TaskWorkerHandle {
    let notify = Arc::new(Notify::new());
    let cancellations: Arc<RwLock<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let handle = TaskWorkerHandle {
        notify: Arc::clone(&notify),
        cancellation_notify: Arc::new(Notify::new()),
        cancellations: Arc::clone(&cancellations),
        shutdown_tx,
        permits: permits.clone(),
    };

    tokio::spawn(cancellation::run(
        db.clone(),
        plugin_registry.clone(),
        handle.cancellation_notify.clone(),
        shutdown_rx.clone(),
    ));
    tokio::spawn(async move {
        let mut cleanup_deadline = tokio::time::Instant::now();
        if let Ok(requeued) = repo::requeue_interrupted_tasks(db.pool()).await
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
            if cleanup_deadline <= tokio::time::Instant::now() {
                recovery::prune_expired(&db).await;
                if repo::prune_task_deltas(db.pool()).await.is_err() {
                    tracing::warn!("文本回放清理失败");
                }
                cleanup_deadline = tokio::time::Instant::now() + Duration::from_secs(6 * 3600);
            }

            let permit = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => break,
                permit = permits.clone().acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => break,
                }
            };

            match repo::claim_next_queued_task(db.pool()).await {
                Ok(Some(task)) => {
                    let db_clone = db.clone();
                    let replay_clone = text_replay.clone();
                    let storage_clone = storage.clone();
                    let registry_clone = plugin_registry.clone();
                    let client_clone = Arc::clone(&http_client);
                    let cancel_map = Arc::clone(&cancellations);
                    let mut stopped = shutdown_rx.clone();

                    tokio::spawn(async move {
                        let _permit = permit;
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        {
                            let mut guard = cancel_map.write().await;
                            guard.insert(task.id.clone(), cancel_tx.clone());
                        }

                        tokio::select! {
                            biased;
                            _ = stopped.changed() => {}
                            _ = execute_task(
                                db_clone, replay_clone, storage_clone, registry_clone,
                                client_clone, task.clone(), cancel_rx,
                            ) => {}
                        }

                        let mut guard = cancel_map.write().await;
                        if guard
                            .get(&task.id)
                            .is_some_and(|current| current.same_channel(&cancel_tx))
                        {
                            guard.remove(&task.id);
                        }
                    });
                }
                Ok(None) => {
                    drop(permit);
                    tokio::select! {
                        _ = notify.notified() => {}
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown_rx.changed() => break,
                    }
                }
                Err(err) => {
                    drop(permit);
                    tracing::error!(%err, "failed to claim queued task");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown_rx.changed() => break,
                    }
                }
            }
        }
    });

    handle
}

enum TaskOutcome {
    Text(TextResult),
    Media(MediaGenerationResult),
}

#[derive(Debug)]
enum TaskRunError {
    Cancelled,
    Failed { code: String, message: String },
}

impl TaskRunError {
    fn failed(code: &str, message: &str) -> Self {
        Self::Failed {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

async fn execution(db: &Database, task: &TaskRow) -> Result<(bool, i64, String), TaskRunError> {
    beeftv_db::repo_team_ledger::jobs::execution(db.pool(), &task.user_id, &task.id)
        .await
        .map_err(|_| TaskRunError::failed("REQUEST_NOT_SENT", "团队任务回执不可用"))?
        .ok_or_else(|| TaskRunError::failed("REQUEST_NOT_SENT", "团队授权或预留已失效"))
}

async fn reconcile_team(db: &Database, task: &TaskRow) {
    if task.task_type.starts_with("team_")
        && beeftv_db::repo_team_ledger::jobs::reconcile(db.pool(), &task.user_id)
            .await
            .is_err()
    {
        tracing::warn!("团队结算暂不可用，保留原始回执等待复核");
    }
}

async fn transcribe(
    db: &Database,
    task: &TaskRow,
    input: &Value,
    storage: &LocalResourceStore,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(), TaskRunError> {
    if task.task_type == "team_transcription" || (task.task_type=="timeline_transcription" && task.provider=="beeftv"){
        if task.attempts > 1 {
            return Err(TaskRunError::failed(
                "SUBMISSION_UNKNOWN",
                "未重复提交云端识别请求",
            ));
        }
        if task.task_type=="team_transcription" && execution(db, task).await?.2 != "transcription" {
            return Err(TaskRunError::failed("REQUEST_NOT_SENT", "转写回执不匹配"));
        }
    }
    let data = transcription::run(db, task, input, storage, cancel).await?;
    match repo::complete_task_succeeded(db.pool(), &task.id, &data.to_string(), "").await {
        Ok(true) => Ok(()),
        Ok(false) => Err(TaskRunError::Cancelled),
        Err(_) => Err(TaskRunError::failed(
            "SUBMISSION_UNKNOWN",
            "转写已完成但结果未保存",
        )),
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
    let input: Value = serde_json::from_str(&task.input_json).unwrap_or(Value::Null);
    let kind = normalize_task_mode(&task.task_type, &input);
    let production = !task.task_type.starts_with("team_")
        && [input.get("workflowStepId"), input["metadata"].get("workflowStepId")]
            .into_iter().flatten().any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()));
    let result = if task.task_type == "timeline_render" {
        timeline::run(&db,&task,&input,&storage,&mut cancel_rx).await
    } else if matches!(
        task.task_type.as_str(),
        "team_transcription" | "team_local_transcription" | "timeline_transcription"
    ) {
        transcribe(&db, &task, &input, &storage, &mut cancel_rx).await
    } else if recovery::can_resume_locally(&task) {
        recovery::resume(&db, &storage, &http_client, &task, &kind).await
    } else {
        match dispatch(
            &db,
            &text_replay,
            &storage,
            &plugin_registry,
            &http_client,
            &task,
            &kind,
            input,
            &mut cancel_rx,
        )
        .await
        {
            Ok(output) => recovery::finish(&db, &storage, &http_client, &task, &kind, output).await,
            Err(error) => Err(error),
        }
    };

    let status = match result {
        Ok(()) => "succeeded",
        Err(TaskRunError::Cancelled) => {
            let _ = repo::cancel_task(db.pool(), &task.user_id, &task.id).await;
            "cancelled"
        }
        Err(TaskRunError::Failed { code, message }) => {
            let accepted = !task.provider_request_id.trim().is_empty();
            let code = if task.error_code == "DELIVERY_PENDING"
                && !matches!(code.as_str(), "BINDING_PENDING" | "UNRECOVERABLE")
            {
                "DELIVERY_PENDING"
            } else if accepted
                && !matches!(
                    code.as_str(),
                    "UPSTREAM_FAILED" | "UNRECOVERABLE" | "BINDING_PENDING" | "DELIVERY_PENDING"
                )
            {
                "PROVIDER_POLL_PENDING"
            } else {
                &code
            };
            match repo::complete_task_failed(db.pool(), &task.id, &message, code).await {
                Ok(true) => "failed",
                Ok(false) => "cancelled",
                Err(_) => {
                    tracing::error!("failed to persist task outcome");
                    "failed"
                }
            }
        }
    };
    if status == "cancelled" {
        recovery::discard(&db, &task).await;
    }
    reconcile_team(&db, &task).await;
    if production && beeftv_db::repo_project_workflows::capture_task(db.pool(), &task.user_id, &task.id).await.is_err() {
        tracing::warn!("制作步骤关联尚未写入，保留原任务供项目回读时核对");
    }
    text_replay
        .close(&task.id, json!({ "status": status }).to_string())
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    db: &Database,
    text_replay: &TextReplayHub,
    storage: &LocalResourceStore,
    plugin_registry: &PluginRegistry,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    kind: &str,
    mut input: Value,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TaskOutcome, TaskRunError> {
    let media = matches!(kind, "image" | "video" | "audio");
    let accepted = !task.provider_request_id.trim().is_empty();
    if (accepted && !media)
        || (!accepted && task.attempts > 1 && task.error_code != "RETRY_AUTHORIZED")
    {
        return Err(TaskRunError::failed(
            "SUBMISSION_UNKNOWN",
            "无法确认原任务的提交状态，未重复请求模型",
        ));
    }
    if matches!(
        task.task_type.as_str(),
        "cloud_agent" | "cloud_agent_step" | "agent_memory_compact"
    ) {
        return Err(TaskRunError::failed(
            "INVALID_REQUEST",
            "旧版内置 Agent 任务类型已停用",
        ));
    }
    #[cfg(test)]
    if task.provider == "mock" && !accepted {
        return if media {
            fixtures::run_mock_media_task(db, task, kind, cancel_rx).await
        } else {
            fixtures::run_mock_text_task(db, text_replay, task, cancel_rx)
                .await
                .map(|text| {
                    TaskOutcome::Text(TextResult {
                        text,
                        ..Default::default()
                    })
                })
        };
    }
    if task.task_type.starts_with("team_") && !accepted && task.attempts == 1 {
        beeftv_db::repo_team_ai::verify_task_skills(db.pool(), &task.user_id, &task.id)
            .await
            .map_err(|_| {
                TaskRunError::failed("REQUEST_NOT_SENT", "团队技能授权已变化，未发出请求")
            })?;
    }
    let provider = resolve_task_provider(db, task, &input).await?;
    let selected = provider.plugin_id.as_deref().or_else(|| {
        (!media).then(|| input.pointer("/config/apiFormat").and_then(Value::as_str).unwrap_or_default())
    });
    if !accepted
        && let Some(reason) = selected.and_then(|id| plugin_registry.blocked_reason(id))
    {
        return Err(TaskRunError::failed("REQUEST_NOT_SENT", &reason));
    }
    if media && (task.task_type.starts_with("team_") || team_media::is_personal_upscale(task))
        && provider.provider_label == "beeftv" {
        return team_media::run(db, storage, task, &provider, kind, &input, cancel_rx).await;
    }
    let client = provider.client(http_client)?;
    let http_client = &client;
    if provider.model.trim().is_empty() {
        return Err(TaskRunError::failed(
            "MODEL_NOT_CONFIGURED",
            "未指定模型且渠道没有默认模型",
        ));
    }
    let stage = if accepted { "polling" } else { "submitting" };
    match repo::update_task_progress(db.pool(), &task.id, stage, task.progress, None).await {
        Ok(true) => {}
        Ok(false) => return Err(TaskRunError::Cancelled),
        Err(_) => {
            return Err(TaskRunError::failed(
                "REQUEST_NOT_SENT",
                "任务状态不可写，未发出请求",
            ));
        }
    }
    if !accepted {
        hydrate_reference_media_urls(db, storage, &task.user_id, &mut input).await;
        if task.task_type.starts_with("team_")
            && ["referenceImages", "referenceVideos", "referenceAudios"]
                .iter()
                .any(|k| {
                    input[*k]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|v| v["url"].as_str().is_none_or(str::is_empty))
                })
        {
            return Err(TaskRunError::failed(
                "REQUEST_NOT_SENT",
                "团队素材不可用，未发出请求",
            ));
        }
    }
    if media {
        run_provider_media_task(
            db,
            plugin_registry,
            http_client,
            task,
            kind,
            provider,
            input,
            cancel_rx,
        )
        .await
    } else {
        run_provider_text_task(
            db,
            text_replay,
            http_client,
            task,
            provider,
            &input,
            cancel_rx,
        )
        .await
        .map(TaskOutcome::Text)
    }
}

async fn media_request(
    db: &Database,
    plugin_registry: &PluginRegistry,
    task: &TaskRow,
    kind: &str,
    provider: ResolvedTaskProvider,
    input_val: Value,
) -> Result<(MediaGenerateRequest, PluginRegistry), TaskRunError> {
    let plugin_id = provider
        .plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if kind == "video" {
            "async-video-generic"
        } else {
            "openai-images"
        });
    let (pinned, digest, enabled) = plugin_registry
        .pin_media(plugin_id, &provider.base_url, kind, &provider.model)
        .ok_or_else(|| TaskRunError::failed("PLUGIN_NOT_FOUND", "指定的协议插件不可用"))?;
    if !beeftv_db::repo_plugins::check_binding(
        db.pool(),
        &task.user_id,
        &task.id,
        &task.provider_request_id,
        &digest,
        enabled,
    )
    .await
    .map_err(|_| TaskRunError::failed("REQUEST_NOT_SENT", "未能核对任务与插件"))?
    {
        return Err(TaskRunError::failed(
            "REQUEST_NOT_SENT",
            "插件已停用，或原任务与当前协议版本不符",
        ));
    }
    Ok((
        MediaGenerateRequest {
            resume_provider_request_id: (!task.provider_request_id.trim().is_empty())
                .then(|| task.provider_request_id.clone()),
            kind: kind.to_string(),
            base_url: provider.base_url,
            api_key: provider.api_key,
            secret_key: provider.secret_key,
            model: provider.model,
            prompt: task.prompt.clone(),
            input: input_val,
            plugin_id: Some(plugin_id.to_owned()),
            extra_headers: provider.extra_headers,
        },
        pinned,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn run_provider_media_task(
    db: &Database,
    plugin_registry: &PluginRegistry,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    kind: &str,
    provider: ResolvedTaskProvider,
    input_val: Value,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TaskOutcome, TaskRunError> {
    let (req, pinned) = media_request(db, plugin_registry, task, kind, provider, input_val).await?;
    let db_sub = db.clone();
    let task_id_sub = task.id.clone();
    let db_prog = db.clone();
    let task_id_prog = task.id.clone();

    let gen_result = execute_media_generation(
        http_client,
        &pinned,
        &req,
        move |provider_req_id| {
            let db_inner = db_sub.clone();
            let tid = task_id_sub.clone();
            async move {
                match repo::set_task_provider_request_id(db_inner.pool(), &tid, &provider_req_id)
                    .await
                {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(MediaProtocolError::Cancelled),
                    Err(_) => Err(MediaProtocolError::ReceiptUnavailable),
                }
            }
        },
        move |stage, progress| {
            let db_inner = db_prog.clone();
            let tid = task_id_prog.clone();
            async move {
                let _ =
                    repo::update_task_progress(db_inner.pool(), &tid, &stage, progress, None).await;
            }
        },
        cancel_rx,
    )
    .await;

    match gen_result {
        Ok(res) => Ok(TaskOutcome::Media(res)),
        Err(MediaProtocolError::Cancelled) => Err(TaskRunError::Cancelled),
        Err(MediaProtocolError::UpstreamFailed(_)) => Err(TaskRunError::failed(
            "UPSTREAM_FAILED",
            "上游报告生成失败，请核对原任务",
        )),
        Err(_) => {
            let accepted = repo::get_task(db.pool(), &task.user_id, &task.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|t| !t.provider_request_id.trim().is_empty());
            if accepted {
                Err(TaskRunError::failed(
                    "PROVIDER_POLL_PENDING",
                    "上游任务已受理，请继续取回原结果",
                ))
            } else {
                Err(TaskRunError::failed(
                    "SUBMISSION_UNKNOWN",
                    "未取得可靠的上游回执，未自动重新生成",
                ))
            }
        }
    }
}

async fn run_provider_text_task(
    db: &Database,
    text_replay: &TextReplayHub,
    http_client: &SafeHttpClient,
    task: &TaskRow,
    provider: ResolvedTaskProvider,
    input: &Value,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TextResult, TaskRunError> {
    let official = provider.provider_label == "beeftv";
    let protocol = provider
        .plugin_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if official {
                None
            } else {
                input.pointer("/config/apiFormat").and_then(Value::as_str)
            }
        })
        .unwrap_or_default();
    let req = TextRequest::prepare(
        protocol,
        &provider.base_url,
        &provider.model,
        &provider.api_key,
        &provider.extra_headers,
        official,
        &task.prompt,
        input,
    )
    .map_err(|message| TaskRunError::failed("CONFIG_INVALID", message))?;
    let stage = if req.stream {
        "streaming"
    } else {
        "submitting"
    };
    match repo::update_task_progress(db.pool(), &task.id, stage, 10, None).await {
        Ok(true) if !*cancel_rx.borrow() => {}
        Ok(_) => return Err(TaskRunError::Cancelled),
        Err(_) => {
            return Err(TaskRunError::failed(
                "REQUEST_NOT_SENT",
                "任务状态不可写，未发出请求",
            ));
        }
    }

    let cancelled_flag = Arc::new(AtomicBool::new(*cancel_rx.borrow()));
    let flag_for_cb = Arc::clone(&cancelled_flag);
    let mut acc = String::new();
    let mut chunk_count: usize = 0;

    let stream_fut = req.send(http_client, |delta| {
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
        Ok(output) if output.text.trim().is_empty() && output.tool_calls.is_empty() => Err(
            TaskRunError::failed("NO_RESULT", "上游未返回可用文本，请核对原任务"),
        ),
        Ok(output) => Ok(output),
        Err(ProviderClientError::Cancelled) => Err(TaskRunError::Cancelled),
        Err(ProviderClientError::UpstreamStatus { status, .. }) => Err(TaskRunError::Failed {
            code: format!("UPSTREAM_{status}"),
            message: format!("上游模型接口返回 HTTP {status}"),
        }),
        Err(_) => Err(TaskRunError::failed(
            "SUBMISSION_UNKNOWN",
            "文本请求中断，请核对原任务",
        )),
    }
}
