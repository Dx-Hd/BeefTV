//! 后台任务队列。只允许新任务提交，已受理原单和未完成交付单独恢复。

pub mod ark;
mod channel;
mod managed;
pub mod references;
pub mod team_media;
mod timeline;
pub mod transcription;
pub use managed::bind_managed_task;
mod cancellation;
#[cfg(test)]
mod fixtures;
mod recovery;
mod runtime;
pub use runtime::{TaskWorkerHandle, spawn_hosted_task_worker, spawn_task_worker};
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
#[path = "../../beeftv-api/tests/support/fixtures.rs"]
mod samples;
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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::watch;

use channel::{ResolvedTaskProvider, normalize_task_mode, resolve_task_provider};

enum TaskOutcome {
    Text(TextResult),
    Media(MediaGenerationResult),
    Managed(MediaGenerationResult, Value),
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
    if task.task_type == "team_transcription"
        || (task.task_type == "timeline_transcription" && task.provider == "beeftv")
    {
        if task.attempts > 1 {
            return Err(TaskRunError::failed(
                "SUBMISSION_UNKNOWN",
                "未重复提交云端识别请求",
            ));
        }
        if task.task_type == "team_transcription" && execution(db, task).await?.2 != "transcription"
        {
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

#[allow(clippy::too_many_arguments)]
async fn execute_task(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    http_client: Arc<SafeHttpClient>,
    task: TaskRow,
    mut cancel_rx: watch::Receiver<bool>,
    ark: Option<ark::Host>,
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    let input: Value = serde_json::from_str(&task.input_json).unwrap_or(Value::Null);
    let kind = normalize_task_mode(&task.task_type, &input);
    let delivery = recovery::Context {
        db: &db,
        storage: &storage,
        client: &http_client,
        plugins: &plugin_registry,
        task: &task,
        kind: &kind,
        slot: Some(permit),
        cancel: cancel_rx.clone(),
    };
    let production = !task.task_type.starts_with("team_")
        && [
            input.get("workflowStepId"),
            input["metadata"].get("workflowStepId"),
        ]
        .into_iter()
        .flatten()
        .any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()));
    let result = if task.task_type == "timeline_render" {
        timeline::run(&db, &task, &input, &storage, &mut cancel_rx, delivery.slot).await
    } else if matches!(
        task.task_type.as_str(),
        "team_transcription" | "team_local_transcription" | "timeline_transcription"
    ) {
        transcribe(&db, &task, &input, &storage, &mut cancel_rx).await
    } else if recovery::can_resume_locally(&task) {
        recovery::resume(delivery).await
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
            ark.as_ref(),
        )
        .await
        {
            Ok(output) => recovery::finish(delivery, output).await,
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
    if production
        && beeftv_db::repo_project_workflows::capture_task(db.pool(), &task.user_id, &task.id)
            .await
            .is_err()
    {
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
    ark: Option<&ark::Host>,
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
        beeftv_db::repo_team_ai::verify_task_skills(db, &task.user_id, &task.id)
            .await
            .map_err(|_| {
                TaskRunError::failed("REQUEST_NOT_SENT", "团队技能授权已变化，未发出请求")
            })?;
    }
    let provider = resolve_task_provider(db, task, &input).await?;
    let selected = provider.plugin_id.as_deref().or_else(|| {
        (!media).then(|| {
            input
                .pointer("/config/apiFormat")
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
    });
    if !accepted && let Some(reason) = selected.and_then(|id| plugin_registry.blocked_reason(id)) {
        return Err(TaskRunError::failed("REQUEST_NOT_SENT", &reason));
    }
    if media && team_media::personal::selected(task, &input) {
        return team_media::personal::run(db, storage, task, &provider, kind, &input, cancel_rx)
            .await;
    }
    if media
        && (task.task_type.starts_with("team_") || team_media::is_personal_upscale(task))
        && provider.provider_label == "beeftv"
    {
        return team_media::run(db, storage, task, &provider, kind, &input, cancel_rx).await;
    }
    if provider.model.trim().is_empty() {
        return Err(TaskRunError::failed(
            "MODEL_NOT_CONFIGURED",
            "未指定模型且渠道没有默认模型",
        ));
    }
    let mut client = provider.client(http_client)?;
    let mut pinned = None;
    let mut plan = None;
    let mut reference_leases = Vec::new();
    if !accepted && references::has_references(&input) {
        references::normalize(&mut input)
            .map_err(|e| TaskRunError::failed("REQUEST_NOT_SENT", e.public_message()))?;
        if media {
            let id = provider.protocol(kind);
            let Some((runtime, digest, true)) =
                plugin_registry.pin_media(id, &provider.base_url, kind, &provider.model)
            else {
                return Err(TaskRunError::failed(
                    "REQUEST_NOT_SENT",
                    "协议插件不可用，未上传参考素材",
                ));
            };
            pinned = Some((runtime, digest));
        }
        let rules = pinned
            .as_ref()
            .map_or(plugin_registry, |(registry, _)| registry);
        let checked = references::Plan::inspect(db, &task.user_id, rules, kind, &provider, &input)
            .await
            .map_err(|e| TaskRunError::failed("REQUEST_NOT_SENT", e.public_message()))?;
        reference_leases = tokio::select! {
            biased;
            _=cancel_rx.changed()=>return Err(TaskRunError::Cancelled),
            result=checked.prepare(&mut input,storage,http_client)=>result
                .map_err(|e|TaskRunError::failed("REQUEST_NOT_SENT",e.public_message()))?,
        };
        plan = Some(checked);
    }
    if !accepted && kind == "video" {
        if provider.plugin_id.as_deref().is_some_and(|id| {
            beeftv_providers::ark_private_assets::video(id, &provider.base_url)
                && plugin_registry.get(id).is_none()
        }) {
            return Err(TaskRunError::failed(
                "REQUEST_NOT_SENT",
                "未找到对应的方舟视频协议，未上传素材",
            ));
        }
        let synced = tokio::select! {
            biased;
            _ = cancel_rx.changed() => return Err(TaskRunError::Cancelled),
            prepared = ark::video::prepare(ark, db, task, &provider, &mut input) => prepared
                .map_err(|e| TaskRunError::failed("REQUEST_NOT_SENT", e.public_message()))?,
        };
        if synced {
            client = client
                .for_origin(&provider.base_url)
                .map_err(|_| TaskRunError::failed("REQUEST_NOT_SENT", "方舟生成服务地址无效"))?;
        }
    }
    if let Some(checked) = plan {
        tokio::select! {
            biased;
            _=cancel_rx.changed()=>return Err(TaskRunError::Cancelled),
            result=checked.finish(kind,&mut input,storage,http_client)=>result
                .map_err(|e|TaskRunError::failed("REQUEST_NOT_SENT",e.public_message()))?,
        }
    }
    let plugin_registry = if let Some((runtime, digest)) = &pinned {
        if !plugin_registry
            .pin_media(
                provider.protocol(kind),
                &provider.base_url,
                kind,
                &provider.model,
            )
            .is_some_and(|(_, current, enabled)| enabled && current == *digest)
        {
            return Err(TaskRunError::failed(
                "REQUEST_NOT_SENT",
                "准备素材期间协议插件已变化，请重新提交",
            ));
        }
        runtime
    } else {
        plugin_registry
    };
    let http_client = &client;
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
    let result = if media {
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
    };
    // Providers may report an unreadable reference without a distinct error
    // code. Recheck its copy on the next request, never resubmit this one.
    if result.is_err() {
        for lease in reference_leases {
            lease.invalidate();
        }
    }
    result
}

async fn media_request(
    db: &Database,
    plugin_registry: &PluginRegistry,
    task: &TaskRow,
    kind: &str,
    provider: ResolvedTaskProvider,
    input_val: Value,
) -> Result<(MediaGenerateRequest, PluginRegistry), TaskRunError> {
    let plugin_id = provider.protocol(kind).to_owned();
    let (pinned, digest, enabled) = plugin_registry
        .pin_media(&plugin_id, &provider.base_url, kind, &provider.model)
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
            plugin_id: Some(plugin_id),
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
        &http_client.streaming_media(),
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
        Err(MediaProtocolError::NotSubmitted) => Err(TaskRunError::failed(
            "REQUEST_NOT_SENT",
            "请求未发送，请检查协议参数、参考素材和渠道连接",
        )),
        Err(MediaProtocolError::Rejected {
            input_rejected: true,
            ..
        }) => Err(TaskRunError::failed(
            "CONTENT_POLICY_VIOLATION",
            "上游未通过输入审核，请修改提示词或参考素材",
        )),
        Err(MediaProtocolError::Rejected { status, .. }) => Err(TaskRunError::failed(
            "UPSTREAM_FAILED",
            &format!("上游拒绝了生成请求（HTTP {status}），请核对渠道设置和参数"),
        )),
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
