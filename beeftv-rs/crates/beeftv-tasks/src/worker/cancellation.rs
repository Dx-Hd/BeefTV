//! 上游取消单独调度，避免生成并发耗尽后无法核对已取消任务。
use super::{media_request, normalize_task_mode, resolve_task_provider};
use beeftv_db::{
    Database,
    models::TaskRow,
    repo::{self, CancellationObservation as Observation},
};
use beeftv_providers::{
    client::SafeHttpClient,
    media_protocol::{ProviderCancellation, reconcile_cancellation},
    plugin_runtime::PluginRegistry,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Notify, watch};

async fn observe(db: &Database, registry: &PluginRegistry, task: &TaskRow) -> Observation {
    let Ok(input) = serde_json::from_str(&task.input_json) else {
        return Observation::Unavailable;
    };
    let kind = normalize_task_mode(&task.task_type, &input);
    if !matches!(kind.as_str(), "image" | "video" | "audio") {
        return Observation::Unsupported;
    }
    let Ok(provider) = resolve_task_provider(db, task, &input).await else {
        return Observation::Unavailable;
    };
    if super::team_media::personal::selected(task, &input) {
        return super::team_media::personal::observe(db, &provider, task, &kind).await;
    }
    if (task.task_type.starts_with("team_") || super::team_media::is_personal_upscale(task))
        && provider.provider_label == "beeftv"
    {
        return super::team_media::observe(&provider, task, &kind).await;
    }
    let Ok(client) = SafeHttpClient::from_env() else {
        return Observation::Unavailable;
    };
    let Ok(client) = provider.client(&client) else {
        return Observation::Unavailable;
    };
    let Ok((req, pinned)) = media_request(db, registry, task, &kind, provider, input).await else {
        return Observation::Unavailable;
    };
    match reconcile_cancellation(&client, &pinned, &req, task.provider_cancel_attempts == 1).await {
        Ok(ProviderCancellation::Confirmed) => Observation::Confirmed,
        Ok(ProviderCancellation::Completed) => Observation::Completed,
        Ok(ProviderCancellation::Failed) => Observation::Failed,
        Ok(ProviderCancellation::Running) => Observation::Running,
        Ok(ProviderCancellation::Unsupported) => Observation::Unsupported,
        Ok(ProviderCancellation::Unknown) | Err(_) => Observation::Unavailable,
    }
}

pub(super) async fn run(
    db: Database,
    registry: PluginRegistry,
    wake: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        match repo::claim_provider_cancellation(db.pool()).await {
            Ok(Some(task)) => {
                let observed = tokio::select! {
                    _=stop.changed()=>return,
                    result=tokio::time::timeout(Duration::from_secs(30),crate::diagnostics::task(&db,&task,observe(&db,&registry,&task)))=>
                        result.unwrap_or(Observation::Unavailable),
                };
                if repo::record_provider_cancellation(db.pool(), &task, observed)
                    .await
                    .is_err()
                {
                    tracing::warn!("上游取消状态保存失败，稍后继续查询原任务");
                }
                super::reconcile_team(&db, &task).await;
                continue;
            }
            Ok(None) => {}
            Err(_) => tracing::warn!("读取待核对取消任务失败"),
        }
        tokio::select! {
            _=stop.changed()=>return,
            _=wake.notified()=>{},
            _=tokio::time::sleep(Duration::from_secs(5))=>{},
        }
    }
}
