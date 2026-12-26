//! 个人超分的报价和执行使用当前个人算力授权，不读取系统目录或团队费率。
use super::*;
use crate::worker::managed;
use beeftv_core::connection;
use beeftv_db::models::TaskRecovery;
use std::path::Path;

pub const UPSCALE: &str = "media.upscale.topaz";
const LEGACY: &str = "legacy-upscale";

pub fn is_personal_upscale(task: &TaskRow) -> bool {
    task.operation == UPSCALE
        && task.provider == "beeftv"
        && matches!(task.task_type.as_str(), "canvas_image" | "canvas_video")
}

pub fn upscale_target_matches(node: &Value, kind: &str, operation: &str, resource: &str) -> bool {
    let meta = &node["metadata"];
    node["type"] == kind
        && (meta.is_null() || meta.is_object())
        && ["storageKey", "content"]
            .iter()
            .all(|k| meta[*k].is_null() || meta[*k] == "")
        && (meta["taskClientOperationId"].is_null()
            || meta["taskClientOperationId"] == ""
            || meta["taskClientOperationId"] == operation)
        && meta
            .pointer("/workflowOperation/config/resourceId")
            .is_none_or(|id| id == resource)
}

fn invalid() -> AppError {
    AppError::conflict("原超分任务与算力连接或上游回执不一致，未提交请求")
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn legacy(task: &TaskRow, input: &Value) -> Run<bool> {
    let receipt = &input["config"]["managedReceipt"];
    let legacy = match field(receipt, "protocol") {
        PROTOCOL => false,
        LEGACY => true,
        _ => return Err(before()),
    };
    let kind = field(input, "mode");
    let u = &input["upscale"];
    let id = &task.provider_request_id;
    if !is_personal_upscale(task)
        || input["config"]["credentialRef"] != "beeftv"
        || field(receipt, "target").is_empty()
        || receipt["model"] != task.model
        || task.task_type != format!("canvas_{kind}")
        || !valid_id(field(u, "resourceId"))
        || field(u, "sha256").len() != 64
        || !matches!(u["scale"].as_i64(), Some(1..=4))
        || !matches!(
            (kind, field(u, "format")),
            ("image", "png" | "jpeg") | ("video", "mp4")
        )
        || (!id.is_empty() && (!valid_id(id) || (!legacy && id != &task.id)))
    {
        return Err(before());
    }
    Ok(legacy)
}

pub fn validate_upscale_recovery(
    dir: &Path,
    task: &TaskRow,
    recover: bool,
) -> Result<(), AppError> {
    if task.status != "failed" {
        return Err(AppError::conflict("当前超分任务不能重新提交"));
    }
    let input: Value = serde_json::from_str(&task.input_json).map_err(|_| invalid())?;
    legacy(task, &input).map_err(|_| invalid())?;
    if recover && task.disposition().1 == Some(TaskRecovery::Bind) {
        return Ok(());
    }
    if recover == task.provider_request_id.is_empty() {
        return Err(AppError::conflict("请核对原任务的回执与费用，未重复提交"));
    }
    managed::resolve(dir, &task.model, &input)
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    Ok(())
}

fn gateway() -> AppError {
    AppError::new(502, "官方超分服务未返回有效回执，请稍后重试")
}

// 超分模型来自专用能力目录。任务受理前冻结当前账号和网关声明，补取时不再探测或切换协议。
pub async fn bind_upscale(dir: &Path, model: &str, submit: bool) -> Result<Value, AppError> {
    let credential = connection::resolve(dir)?;
    let (connection, target) = credential.fingerprints();
    let mut config = json!({"credentialRef":"beeftv","channelId":"beeftv","model":model,
        "managedReceipt":{"connection":connection,"target":target,"model":model,"protocol":PROTOCOL}});
    if submit {
        let provider = provider(dir, &config)?;
        let client = Client::new(&provider).map_err(|_| gateway())?;
        if !client.supports("upscale").await.map_err(|_| gateway())? {
            config["managedReceipt"]["protocol"] = json!(LEGACY);
        }
    }
    Ok(config)
}

fn provider(dir: &Path, config: &Value) -> Result<ResolvedTaskProvider, AppError> {
    managed::resolve(dir, field(config, "model"), &json!({"config":config}))
        .map_err(|_| invalid())?
        .ok_or_else(invalid)
}

pub(super) fn legacy_payload(model: &str, kind: &str, input: &Value, url: &str) -> Run<Value> {
    let (_, mut request) = options("upscale", kind, input, true)?;
    request["model"] = json!(model);
    request[if kind == "image" {
        "image_url"
    } else {
        "video_url"
    }] = json!(url);
    Ok(request)
}

pub async fn estimate_upscale(
    dir: &Path,
    resource: &ResourceRow,
    data: &[u8],
    input: &Value,
) -> Result<f64, AppError> {
    let provider = provider(dir, &input["config"])?;
    let client = Client::new(&provider).map_err(|_| gateway())?;
    let url = client
        .upload(resource, data, field(&input["upscale"], "sha256"))
        .await
        .map_err(|_| gateway())?;
    let request =
        legacy_payload(&provider.model, &resource.kind, input, &url).map_err(|_| gateway())?;
    let quote = client
        .request("/media-upscale/estimate", Some(&request))
        .await
        .map_err(|_| gateway())?;
    if quote["model"] != provider.model
        || quote["currency"] != "CNY"
        || quote["generation_submitted"] != false
    {
        return Err(gateway());
    }
    quote["reservation"]
        .as_f64()
        .filter(|n| n.is_finite() && *n > 0.)
        .ok_or_else(gateway)
}

pub(super) async fn submit_legacy(
    client: &Client<'_>,
    db: &Database,
    task: &TaskRow,
    payload: &Value,
) -> Run<String> {
    let unknown = || TaskRunError::failed("SUBMISSION_UNKNOWN", "超分提交回执待核对，未重复请求");
    let v = client
        .request_with_key("/media-upscale/tasks", Some(payload), Some(&task.id))
        .await
        .map_err(|err| match &err {
            TaskRunError::Failed { code, .. } if code == "UPSTREAM_FAILED" => err,
            _ => unknown(),
        })?;
    let id = field(&v, "task_id");
    if !valid_id(id)
        || v.get("model").is_some_and(|m| m != &task.model)
        || v.get("media_type")
            .is_some_and(|k| k.as_str() != task.task_type.strip_prefix("canvas_"))
    {
        return Err(unknown());
    }
    match repo::set_task_provider_request_id(db.pool(), &task.id, id).await {
        Ok(true) => Ok(id.to_owned()),
        Ok(false) => Err(TaskRunError::Cancelled),
        Err(_) => Err(unknown()),
    }
}

async fn receipt(client: &Client<'_>, id: &str, kind: &str) -> Run<Value> {
    if !valid_id(id) {
        return Err(pending());
    }
    let v = client
        .request(&format!("/media-upscale/tasks/{id}"), None)
        .await?;
    if v["task_id"] != id || v["model"] != client.provider.model || v["media_type"] != kind {
        return Err(pending());
    }
    Ok(v)
}

pub(super) async fn poll_legacy(
    client: &Client<'_>,
    id: &str,
    kind: &str,
    cancel: &mut watch::Receiver<bool>,
) -> Run<TaskOutcome> {
    for _ in 0..300 {
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        let v = tokio::select! {
            _=cancel.changed()=>return Err(TaskRunError::Cancelled),
            v=receipt(client,id,kind)=>v?,
        };
        match field(&v, "status") {
            "completed"
                if !matches!(
                    field(&v, "billing_status"),
                    "precharged" | "pending" | "reserved"
                ) =>
            {
                // 只允许从冻结的任务号读取内容，忽略回执给出的 URL。
                return Ok(TaskOutcome::Media(MediaGenerationResult {
                    provider_request_id: id.to_owned(),
                    direct: false,
                    outputs: vec![MediaOutput {
                        kind: kind.to_owned(),
                        url: String::new(),
                        b64_json: String::new(),
                        mime_type: String::new(),
                        width: 0,
                        height: 0,
                        duration_ms: 0,
                    }],
                }));
            }
            "failed" | "cancelled"
                if matches!(field(&v, "billing_status"), "refunded" | "not_charged" | "") =>
            {
                return Err(TaskRunError::failed(
                    "UPSTREAM_FAILED",
                    "官方超分任务已失败或取消",
                ));
            }
            "queued" | "in_progress" | "cancelling" | "unknown" => {}
            _ => return Err(pending()),
        }
        tokio::select! {_=cancel.changed()=>return Err(TaskRunError::Cancelled),_=tokio::time::sleep(Duration::from_secs(5))=>{}}
    }
    Err(pending())
}

pub(super) async fn observe_legacy(
    client: &Client<'_>,
    task: &TaskRow,
    kind: &str,
) -> repo::CancellationObservation {
    use repo::CancellationObservation::*;
    let id = &task.provider_request_id;
    if !valid_id(id) {
        return Unavailable;
    }
    if task.provider_cancel_attempts == 1 {
        let path = format!("/media-upscale/tasks/{id}/cancel");
        let Ok(reply) = client.request(&path, Some(&json!({}))).await else {
            return Unavailable;
        };
        if reply["task_id"] != *id || reply["cancellation_requested"] != true {
            return Unavailable;
        }
    }
    let Ok(v) = receipt(client, id, kind).await else {
        return Unavailable;
    };
    match field(&v, "status") {
        "cancelled" => Confirmed,
        "completed" => Completed,
        "failed" if v["billing_status"] == "refunded" => Confirmed,
        "failed" => Failed,
        _ => Running,
    }
}

pub(crate) async fn download_legacy(
    db: &Database,
    task: &TaskRow,
) -> Option<(Vec<u8>, Option<String>)> {
    use crate::delivery::MAX_REMOTE_MEDIA_BYTES;
    let saved = repo::get_task(db.pool(), &task.user_id, &task.id)
        .await
        .ok()??;
    let input: Value = serde_json::from_str(&saved.input_json).ok()?;
    if saved.status != "running"
        || saved.input_json != task.input_json
        || saved.provider_request_id.is_empty()
        || !legacy(&saved, &input).ok()?
    {
        return None;
    }
    let provider = provider(db.data_dir(), &input["config"]).ok()?;
    let url = format!(
        "{}/media-upscale/tasks/{}/content",
        provider.base_url, saved.provider_request_id
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {}", provider.api_key)).ok()?,
    );
    // 仅此 GET 遵循对象存储重定向。SafeHttpClient 在跨源前剥离鉴权头。
    let mut response = SafeHttpClient::from_env()
        .ok()?
        .send_json(Method::GET, &url, headers, None)
        .await
        .ok()?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|n| n > MAX_REMOTE_MEDIA_BYTES as u64)
    {
        return None;
    }
    let mime = response
        .headers()
        .get("content-type")
        .and_then(|m| m.to_str().ok())
        .map(str::to_owned);
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > MAX_REMOTE_MEDIA_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some((bytes, mime))
}
