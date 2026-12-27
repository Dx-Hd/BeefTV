use super::{
    ApiError, AppError, AppState, SafeHttpClient, legacy_storage, playback, r2, repo,
    storage_mismatch, upload,
};
use beeftv_db::repo::cleanup::{self, Checked, Deletion, Job};
use std::{collections::BTreeMap, time::Duration};

type Result<T> = std::result::Result<T, ApiError>;

fn accepted<T>(outcome: Checked<T>) -> Result<T> {
    match outcome {
        Checked::Ready(item) => Ok(item),
        Checked::Changed => Err(AppError::conflict("删除条件已变化，请刷新后核对").into()),
        Checked::Blocked(refs) => {
            let details = BTreeMap::from([("references".into(), serde_json::json!(refs))]);
            Err(AppError::conflict("仍有业务引用，无法删除")
                .with_details(details)
                .into())
        }
    }
}

async fn check_local(s: &AppState, key: &str) -> Result<()> {
    s.storage
        .check_owned_object(&s.workspace_id, key)
        .await
        .map_err(|_| AppError::conflict("资源文件或目录异常，已保留原记录"))?;
    Ok(())
}

async fn remove_local(s: &AppState, key: &str) -> Result<()> {
    check_local(s, key).await?;
    s.storage
        .delete_object(key)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}

async fn remove_exclusive(s: &AppState, plan: &Deletion) -> Result<()> {
    if let Some(key) = &plan.legacy_key {
        return remove_local(s, key).await;
    }
    // Preflight all files before unlinking any, including a legacy bucket that
    // may have changed since the asset was registered.
    let mut buckets = Vec::new();
    for item in &plan.files {
        if !item.exclusive {
            continue;
        }
        let r = &item.resource;
        match r.provider.as_str() {
            "" | "local" => check_local(s, &r.object_key).await?,
            "s3" => {
                let cfg = legacy_storage(s, r)?;
                r2::validate_binding(&cfg, &r.endpoint, &r.bucket, &r.object_key)
                    .map_err(storage_mismatch)?;
                buckets.push((cfg, &r.object_key));
            }
            _ => return Err(AppError::conflict("资源存储信息不足，已保留资源记录").into()),
        }
    }
    for item in &plan.files {
        let r = &item.resource;
        if r.kind == "video" && r.provider == "local" {
            playback::discard(s, r).await?;
        }
    }
    for (cfg, key) in buckets {
        let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
        tokio::time::timeout(
            Duration::from_secs(15),
            r2::delete_object(&client, &cfg, key),
        )
        .await
        .map_err(|_| AppError::new(504, "对象删除超时，已保留记录"))?
        .map_err(|_| AppError::new(502, "对象删除未完成，已保留记录"))?;
    }
    for item in &plan.files {
        if item.exclusive && matches!(item.resource.provider.as_str(), "" | "local") {
            remove_local(s, &item.resource.object_key).await?;
        }
    }
    Ok(())
}

async fn finish(s: &AppState, plan: Deletion) -> Result<()> {
    if let Err(err) = remove_exclusive(s, &plan).await {
        plan.rollback().await?;
        return Err(err);
    }
    let derived = plan
        .files
        .iter()
        .filter(|f| matches!(f.resource.kind.as_str(), "image" | "video"))
        .map(|f| f.resource.clone())
        .collect::<Vec<_>>();
    plan.commit().await?;
    for row in derived {
        beeftv_tasks::delivery::preview::discard(&s.db, &row).await;
    }
    Ok(())
}

pub(super) async fn resource(s: &AppState, id: &str) -> Result<()> {
    let key = repo::resource_upload_key(s.db.pool(), &s.workspace_id, id).await?;
    let _upload = upload::lock(s, key.as_deref().unwrap_or(id)).await;
    let _playback = playback::CACHE.lock().await;
    let plan = accepted(cleanup::resource(s.db.pool(), &s.workspace_id, id).await?)?;
    finish(s, plan).await
}

pub(crate) async fn asset(s: &AppState, id: &str, expected: &str) -> Result<()> {
    let job = accepted(cleanup::schedule_asset(s.db.pool(), &s.workspace_id, id, expected).await?)?;
    execute(s, &job).await
}

async fn execute(s: &AppState, job: &Job) -> Result<()> {
    let _playback = playback::CACHE.lock().await;
    let plan = accepted(cleanup::prepare(s.db.pool(), &s.workspace_id, job).await?)?;
    finish(s, plan).await
}

async fn drain(s: &AppState) -> Result<()> {
    for job in cleanup::due(s.db.pool(), &s.workspace_id).await? {
        if s.worker.is_draining() {
            break;
        }
        if let Err(err) = execute(s, &job).await {
            cleanup::defer(s.db.pool(), &s.workspace_id, &job).await?;
            if err.0.status != 409 {
                tracing::warn!(status = err.0.status, "资源清理未完成，稍后复核")
            }
        }
    }
    Ok(())
}

pub(crate) fn start(state: &AppState) {
    let s = state.clone();
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(Duration::from_secs(15));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut next_expire = tokio::time::Instant::now();
        while !s.worker.is_draining() {
            let now = ticks.tick().await;
            if s.worker.is_draining() || s.db.pool().is_closed() {
                break;
            }
            if now >= next_expire {
                if crate::routes_chunked_upload::expire(&s).await.is_err() {
                    tracing::warn!("分片上传过期清理未完成")
                }
                next_expire = now + Duration::from_secs(300);
            }
            if drain(&s).await.is_err() {
                tracing::warn!("待清理资源复核未完成")
            }
        }
    });
}
