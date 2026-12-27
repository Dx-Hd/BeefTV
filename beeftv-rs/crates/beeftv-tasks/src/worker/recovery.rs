//! 交付与上游提交分离。已受理任务可以再次查询，已保存的产物和已写入的绑定不重复执行。

mod download;
use super::{MediaGenerationResult, PluginRegistry, TaskOutcome, TaskRunError};
use crate::delivery::{DeliveredItem, deliver_task_bindings, materialize_output};
use beeftv_core::{crypto, password::sha256_hex};
use beeftv_db::{Database, models::TaskRow, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_providers::{client::SafeHttpClient, plugin_runtime::MediaOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::fs;

const MAX_AGE: Duration = Duration::from_secs(7 * 86400);

fn folder(db: &Database) -> PathBuf {
    db.data_dir().join("pending-media")
}

fn prefix(task: &TaskRow) -> String {
    sha256_hex(&format!("{}:{}", task.user_id, task.id))
}

fn source_path(db: &Database, task: &TaskRow, index: usize) -> PathBuf {
    folder(db).join(format!("{}-{index}.enc", prefix(task)))
}

// 同步请求没有可轮询的上游号。只有未交付的原始输出需要临时密封，不能把签名 URL 写入任务或日志。
async fn seal_source(
    db: &Database,
    task: &TaskRow,
    index: usize,
    out: &MediaOutput,
) -> Result<(), TaskRunError> {
    let error = || {
        TaskRunError::failed(
            "SUBMISSION_UNKNOWN",
            "原始产物暂存失败，请核对原单，未重新生成",
        )
    };
    let raw = serde_json::to_string(out).map_err(|_| error())?;
    let encrypted = crypto::encrypt(db.data_dir(), &raw).map_err(|_| error())?;
    let path = source_path(db, task, index);
    fs::create_dir_all(folder(db)).await.map_err(|_| error())?;
    fs::write(path, encrypted).await.map_err(|_| error())
}

async fn read_source(
    db: &Database,
    task: &TaskRow,
    index: usize,
) -> Result<MediaOutput, TaskRunError> {
    let unavailable = || {
        TaskRunError::failed(
            "UNRECOVERABLE",
            "原始产物已过期或无法读取，已保留已交付的结果",
        )
    };
    let path = source_path(db, task, index);
    let modified = fs::metadata(&path)
        .await
        .and_then(|m| m.modified())
        .map_err(|_| unavailable())?;
    if modified.elapsed().is_ok_and(|elapsed| elapsed >= MAX_AGE) {
        let _ = fs::remove_file(path).await;
        return Err(unavailable());
    }
    let secret = fs::read_to_string(path).await.map_err(|_| unavailable())?;
    let raw = crypto::decrypt(db.data_dir(), &secret).map_err(|_| unavailable())?;
    serde_json::from_str(&raw).map_err(|_| unavailable())
}

async fn cleanup(db: &Database, task: Option<&TaskRow>) {
    let Ok(mut entries) = fs::read_dir(folder(db)).await else {
        return;
    };
    let start = task.map(prefix);
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some((hash, idx)) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".enc"))
            .map(|s| s.strip_suffix(".part").unwrap_or(s))
            .and_then(|s| s.split_once('-'))
        else {
            continue;
        };
        if hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || idx.parse::<usize>().is_err()
        {
            continue;
        }
        let remove = match &start {
            Some(owner) => hash == owner,
            None => entry
                .metadata()
                .await
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= MAX_AGE),
        };
        if remove {
            let _ = fs::remove_file(entry.path()).await;
        }
    }
}

pub(super) async fn prune_expired(db: &Database) {
    cleanup(db, None).await;
}

pub(super) async fn discard(db: &Database, task: &TaskRow) {
    cleanup(db, Some(task)).await;
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    #[serde(default)]
    direct: bool,
    expected_outputs: usize,
    delivery_slots: Vec<usize>,
    outputs: Vec<DeliveredItem>,
}

fn pending() -> TaskRunError {
    TaskRunError::failed(
        "DELIVERY_PENDING",
        "部分产物尚未保存，请取回原结果，无需再次生成",
    )
}

async fn checkpoint(
    db: &Database,
    task: &TaskRow,
    result: &str,
    code: &str,
) -> Result<(), TaskRunError> {
    match repo::checkpoint_task_delivery(db.pool(), &task.id, result, code).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(TaskRunError::Cancelled),
        Err(_) => Err(TaskRunError::failed(
            "SUBMISSION_UNKNOWN",
            "保存交付进度失败，未重新生成",
        )),
    }
}

impl Progress {
    fn previous(
        task: &TaskRow,
        fresh: Option<&MediaGenerationResult>,
    ) -> Result<Self, TaskRunError> {
        let expected = fresh.map(|response| response.outputs.len());
        if task.error_code != "DELIVERY_PENDING" {
            return Ok(Self {
                direct: fresh.is_some_and(|response| response.direct),
                expected_outputs: expected.unwrap_or_default(),
                ..Self::default()
            });
        }
        let progress: Self = serde_json::from_str(&task.result_json).map_err(|_| pending())?;
        if progress.expected_outputs == 0
            || expected.is_some_and(|n| n != progress.expected_outputs)
            || progress.delivery_slots.len() != progress.outputs.len()
            || progress
                .delivery_slots
                .iter()
                .any(|i| *i >= progress.expected_outputs)
            || progress
                .delivery_slots
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(pending());
        }
        Ok(progress)
    }

    async fn save(&self, db: &Database, task: &TaskRow) -> Result<(), TaskRunError> {
        let raw = serde_json::to_string(self).map_err(|_| pending())?;
        checkpoint(db, task, &raw, "DELIVERY_PENDING").await
    }
}

pub(super) fn can_resume_locally(task: &TaskRow) -> bool {
    task.error_code == "BINDING_PENDING"
        || (task.error_code == "DELIVERY_PENDING"
            && (task.provider_request_id.is_empty()
                || serde_json::from_str::<Progress>(&task.result_json).is_ok_and(|p| p.direct)))
}

pub(super) struct Context<'a> {
    pub db: &'a Database,
    pub storage: &'a LocalResourceStore,
    pub client: &'a SafeHttpClient,
    pub plugins: &'a PluginRegistry,
    pub task: &'a TaskRow,
    pub kind: &'a str,
    pub slot: Option<tokio::sync::OwnedSemaphorePermit>,
    pub cancel: tokio::sync::watch::Receiver<bool>,
}

pub(super) async fn resume(ctx: Context<'_>) -> Result<(), TaskRunError> {
    if ctx.task.error_code == "BINDING_PENDING" {
        let result = serde_json::from_str(&ctx.task.result_json).map_err(|_| binding_failed())?;
        return bind_and_commit(ctx.db, ctx.task, result).await;
    }
    process_media(ctx, None).await
}

pub(super) async fn finish(ctx: Context<'_>, output: TaskOutcome) -> Result<(), TaskRunError> {
    match output {
        TaskOutcome::Text(output) => {
            let task = ctx.task;
            let mut result = json!({"mode":"text","text":output.text,"provider":task.provider,"model":task.model});
            if !output.tool_calls.is_empty() {
                result["toolCalls"] = Value::Array(output.tool_calls);
            }
            bind_and_commit(ctx.db, task, result).await
        }
        TaskOutcome::Media(response) => process_media(ctx, Some((response, Value::Null))).await,
        TaskOutcome::Managed(response, info) => process_media(ctx, Some((response, info))).await,
    }
}

async fn process_media(
    mut ctx: Context<'_>,
    response: Option<(MediaGenerationResult, Value)>,
) -> Result<(), TaskRunError> {
    let (db, storage, task, kind) = (ctx.db, ctx.storage, ctx.task, ctx.kind);
    let (response, extra) = match response {
        Some((media, info)) => (Some(media), info),
        None => (None, Value::Null),
    };
    let mut progress = Progress::previous(task, response.as_ref())?;
    let request_id = response
        .as_ref()
        .map(|r| r.provider_request_id.as_str())
        .unwrap_or(&task.provider_request_id);
    let outputs = response.as_ref().map(|r| &r.outputs);
    if progress.expected_outputs == 0 {
        return Err(if request_id.is_empty() {
            TaskRunError::failed(
                "SUBMISSION_UNKNOWN",
                "上游未返回可用产物或查询编号，请核对原单",
            )
        } else {
            TaskRunError::failed(
                "PROVIDER_POLL_PENDING",
                "上游未返回可用产物，请继续取回原结果",
            )
        });
    }
    if progress.direct
        && let Some(outputs) = outputs
    {
        for (index, output) in outputs.iter().enumerate() {
            seal_source(db, task, index, output).await?;
        }
    }
    progress.save(db, task).await?;
    // Checkpoint before releasing the generation slot. Acquire the transfer
    // slot first so an unavailable CDN cannot grow an unbounded output queue.
    let mut cancel = ctx.cancel.clone();
    if *cancel.borrow() {
        return Err(TaskRunError::Cancelled);
    }
    let mut binary = response.as_ref().and_then(|v| v.binary.as_ref()?.take());
    let transfer = if binary.is_some() {
        None
    } else {
        Some(tokio::select! {
            biased;
            _=cancel.changed()=>return Err(TaskRunError::Cancelled),
            slot=crate::delivery::download_permit()=>slot,
        })
    };
    drop(ctx.slot.take());
    for index in 0..progress.expected_outputs {
        let Err(position) = progress.delivery_slots.binary_search(&index) else {
            continue;
        };
        let cached;
        let out = match outputs {
            Some(fresh) => &fresh[index],
            None => {
                cached = read_source(db, task, index).await?;
                &cached
            }
        };
        if kind == "image" && out.kind != "image" {
            continue;
        }
        let prepare = async {
            let mut staged = crate::delivery::Stage::new(storage, task, out).await?;
            let mime = if out.b64_json.trim().is_empty() {
                download::into_file(&ctx, index, out, &mut staged.file, binary.take()).await?
            } else {
                staged.inline(&out.b64_json).await?;
                out.mime_type.clone()
            };
            staged.validate(db, storage, task, out, &mime).await
        };
        let prepared = tokio::select! {
            biased;
            _=cancel.changed()=>return Err(TaskRunError::Cancelled),
            item=prepare=>item,
        };
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        if let Some(prepared) = prepared {
            materialize_output(db, storage, task, prepared, |item| {
                progress.delivery_slots.insert(position, index);
                progress.outputs.insert(position, item);
                serde_json::to_string(&progress).ok()
            })
            .await
            .ok_or_else(pending)?;
            if progress.direct {
                let _ = fs::remove_file(source_path(db, task, index)).await;
            }
        }
    }
    drop(transfer);
    if progress.outputs.len() != progress.expected_outputs {
        return Err(pending());
    }
    let mut result = media_result(task, kind, request_id, &progress.outputs);
    for key in [
        "imageLayers",
        "usage",
        "metadata",
        "billingState",
        "usageState",
        "quota",
        "reservedQuota",
        "chargedQuota",
        "adjustmentQuota",
        "reconcileDeadline",
    ] {
        if let Some(value) = extra.get(key) {
            result[key] = value.clone();
        }
    }
    bind_and_commit(db, task, result).await
}

fn media_result(task: &TaskRow, kind: &str, request_id: &str, items: &[DeliveredItem]) -> Value {
    let mut result = json!({
        "mode": kind, "provider": task.provider, "model": task.model,
        "providerRequestId": request_id, "outputs": items,
    });
    let media = |item: &DeliveredItem| {
        json!({
            "storageKey": format!("resource:{}", item.resource_id), "url": item.url,
            "dataUrl": "", "mimeType": item.mime_type, "width": item.width,
            "height": item.height, "durationMs": item.duration_ms,
        })
    };
    if kind == "image" {
        result["images"] = Value::Array(items.iter().map(media).collect());
    } else {
        result[kind] = media(&items[0]);
    }
    result
}

fn binding_failed() -> TaskRunError {
    TaskRunError::failed(
        "BINDING_PENDING",
        "原结果已保存，画布尚未全部写入，请取回原结果",
    )
}

async fn bind_and_commit(db: &Database, task: &TaskRow, result: Value) -> Result<(), TaskRunError> {
    let text = result["text"].as_str();
    let items: Vec<DeliveredItem> = if text.is_some() {
        vec![]
    } else {
        serde_json::from_value(result["outputs"].clone()).map_err(|_| binding_failed())?
    };
    if text.is_none() && items.is_empty() {
        return Err(binding_failed());
    }
    let raw = result.to_string();
    checkpoint(db, task, &raw, "BINDING_PENDING").await?;
    if !deliver_task_bindings(db, task, text, &items).await {
        return Err(binding_failed());
    }
    match repo::complete_task_succeeded(db.pool(), &task.id, &raw, text.unwrap_or("")).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(TaskRunError::Cancelled),
        Err(_) => Err(binding_failed()),
    }
}
