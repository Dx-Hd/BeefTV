//! 图片与视频异步任务执行协议（统一驱动 QuickJS 插件与纯 Rust `beeftv.plugin/v2` 声明式协议）。

use crate::channelurl;
use crate::client::{ProviderClientError, SafeHttpClient};
use crate::plugin_runtime::{
    MediaOutput, PluginHttpRequest, PluginRegistry, PluginRuntimeError, ProtocolPlugin,
};
use crate::plugin_v2::{apply_v2_auth, apply_v2_request_signing, V2AuthSpec};
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::multipart::{Form, Part};
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::watch;

const MAX_POLL_ATTEMPTS: usize = 240;
const MAX_CONSECUTIVE_POLL_ERRORS: usize = 8;
const MAX_RESULT_FETCH_ATTEMPTS: usize = 4;
const MAX_BINARY_MEDIA_BYTES: usize = 64 * 1024 * 1024;

fn is_retryable_media_error(err: &MediaProtocolError) -> bool {
    match err {
        MediaProtocolError::Client(ProviderClientError::Http(_)) => true,
        MediaProtocolError::Client(ProviderClientError::UpstreamStatus { status, .. }) => {
            *status == 408 || *status == 429 || *status >= 500
        }
        MediaProtocolError::Client(ProviderClientError::Outbound(
            crate::outbound::OutboundError::InvalidUrl(_),
        )) => true,
        _ => false,
    }
}

async fn sleep_or_cancel(
    delay: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), MediaProtocolError> {
    if *cancel_rx.borrow() {
        return Err(MediaProtocolError::Cancelled);
    }
    if delay.is_zero() {
        return Ok(());
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => Ok(()),
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() {
                Err(MediaProtocolError::Cancelled)
            } else {
                Ok(())
            }
        }
    }
}

enum PluginHttpPayload {
    Json(Value),
    Binary { bytes: Vec<u8>, mime_type: String },
}

#[derive(Debug, Error)]
pub enum MediaProtocolError {
    #[error("协议插件错误: {0}")]
    Plugin(#[from] PluginRuntimeError),
    #[error("上游请求失败: {0}")]
    Client(#[from] ProviderClientError),
    #[error("上游生成失败: {0}")]
    UpstreamFailed(String),
    #[error("轮询等待超时")]
    PollTimeout,
    #[error("上游提交回执未可靠保存，请先核对原任务")]
    ReceiptUnavailable,
    #[error("任务已取消")]
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct MediaGenerateRequest {
    /// 只能来自持久任务记录，不能采用前端载荷中的请求号。
    pub resume_provider_request_id: Option<String>,
    pub kind: String,
    pub base_url: String,
    pub api_key: String,
    pub secret_key: String,
    pub model: String,
    pub prompt: String,
    pub input: Value,
    pub plugin_id: Option<String>,
    pub extra_headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct MediaGenerationResult {
    /// 同步响应的 ID 可能只是日志号，并不代表存在可轮询的生成任务。
    pub direct: bool,
    pub provider_request_id: String,
    pub outputs: Vec<MediaOutput>,
}

fn media_plugin(
    registry: &PluginRegistry,
    req: &MediaGenerateRequest,
) -> Result<ProtocolPlugin, PluginRuntimeError> {
    let id = req
        .plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| {
            if req.kind.eq_ignore_ascii_case("video") {
                "async-video-generic"
            } else {
                "openai-images"
            }
        });
    registry
        .get(id)
        .ok_or_else(|| PluginRuntimeError::NotFound(id.to_string()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderCancellation {
    Confirmed,
    Completed,
    Failed,
    Running,
    Unsupported,
    Unknown,
}

/// 只向已登记的取消和查询地址发请求。即使取消命令成功，也必须核对原任务实际状态。
pub async fn reconcile_cancellation(
    client: &SafeHttpClient,
    registry: &PluginRegistry,
    req: &MediaGenerateRequest,
    request_cancel: bool,
) -> Result<ProviderCancellation, MediaProtocolError> {
    use crate::plugin_runtime::ProtocolEngine;
    use crate::plugin_v2::{build_v2_cancel_request, cancellation_status};
    use ProviderCancellation::*;
    let id = req
        .resume_provider_request_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or(MediaProtocolError::ReceiptUnavailable)?;
    // 路径模板可以承载有层级的任务名，但不能允许任务名切换请求地址、查询或父级路径。
    if id.starts_with('/')
        || id.contains(['?', '#', '\\', '%', ':'])
        || id.split('/').any(|s| matches!(s, "." | ".." | ""))
    {
        return Ok(Unknown);
    }
    let plugin = media_plugin(registry, req)?;
    let ProtocolEngine::DeclarativeV2(spec) = &plugin.engine else {
        return Ok(Unsupported);
    };
    let ctx =
        json!({"kind":req.kind,"model":req.model,"providerRequestId":id,"taskId":id,"input":req.input});
    let Some(cancel) = build_v2_cancel_request(spec, &ctx)? else {
        return Ok(Unsupported);
    };
    if request_cancel {
        let response = send_plugin_request(
            client,
            &req.base_url,
            &req.api_key,
            &req.secret_key,
            plugin.auth_spec(),
            &cancel,
            false,
            &req.extra_headers,
        )
        .await;
        // 超时、空响应和错误都不能作为已取消的证据，仍需查询原任务。
        if let Ok(PluginHttpPayload::Json(body)) = response
            && matches!(
                cancellation_status(spec, &body)?
                    .trim()
                    .to_ascii_lowercase()
                    .as_str(),
                "cancelled" | "canceled"
            )
        {
            return Ok(Confirmed);
        }
    }
    if spec.poll.is_none() {
        return Ok(Unknown);
    }
    let poll = plugin.build_poll_request(&ctx)?;
    let PluginHttpPayload::Json(body) = send_plugin_request(
        client,
        &req.base_url,
        &req.api_key,
        &req.secret_key,
        plugin.auth_spec(),
        &poll,
        false,
        &req.extra_headers,
    )
    .await?
    else {
        return Ok(Unknown);
    };
    let status = cancellation_status(spec, &body)?.trim().to_ascii_lowercase();
    if matches!(status.as_str(), "cancelled" | "canceled")
        || (body["done"] == true && body.pointer("/error/code").and_then(Value::as_i64) == Some(1))
    {
        return Ok(Confirmed);
    }
    let actual = plugin.parse_poll_response(&body)?;
    Ok(match actual.status.as_str() {
        "succeeded" => Completed,
        "failed" if matches!(status.as_str(), "failed" | "fail" | "timeout" | "error") => Failed,
        "pending"
            if matches!(
                status.as_str(),
                "queued"
                    | "pending"
                    | "running"
                    | "processing"
                    | "in_progress"
                    | "submitted"
                    | "starting"
                    | "generating"
            ) =>
        {
            Running
        }
        _ => Unknown,
    })
}

pub async fn execute_media_generation<FSub, FutSub, FProg, FutProg>(
    client: &SafeHttpClient,
    registry: &PluginRegistry,
    req: &MediaGenerateRequest,
    on_submitted: FSub,
    on_progress: FProg,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<MediaGenerationResult, MediaProtocolError>
where
    FSub: FnMut(String) -> FutSub,
    FutSub: std::future::Future<Output = Result<(), MediaProtocolError>>,
    FProg: FnMut(String, i64) -> FutProg,
    FutProg: std::future::Future<Output = ()>,
{
    execute_media_generation_with_delay_unit(
        client,
        registry,
        req,
        on_submitted,
        on_progress,
        cancel_rx,
        Duration::from_secs(1),
    )
    .await
}

async fn execute_media_generation_with_delay_unit<FSub, FutSub, FProg, FutProg>(
    client: &SafeHttpClient,
    registry: &PluginRegistry,
    req: &MediaGenerateRequest,
    mut on_submitted: FSub,
    on_progress: FProg,
    cancel_rx: &mut watch::Receiver<bool>,
    delay_unit: Duration,
) -> Result<MediaGenerationResult, MediaProtocolError>
where
    FSub: FnMut(String) -> FutSub,
    FutSub: std::future::Future<Output = Result<(), MediaProtocolError>>,
    FProg: FnMut(String, i64) -> FutProg,
    FutProg: std::future::Future<Output = ()>,
{
    if *cancel_rx.borrow() {
        return Err(MediaProtocolError::Cancelled);
    }

    let plugin = media_plugin(registry, req)?;

    if let Some(id) = &req.resume_provider_request_id {
        return poll_media_generation(
            client, &plugin, req, id.clone(), on_progress, cancel_rx, delay_unit,
        )
        .await;
    }

    let submit_ctx = json!({
        "kind": req.kind,
        "model": req.model,
        "prompt": req.prompt,
        "input": req.input,
    });
    let submit_http = plugin.build_submit_request(&submit_ctx)?;
    let expect_binary = plugin.expects_binary_payload();
    let submit_payload = tokio::select! {
        res = send_plugin_request(
            client,
            &req.base_url,
            &req.api_key,
            &req.secret_key,
            plugin.auth_spec(),
            &submit_http,
            expect_binary,
            &req.extra_headers,
        ) => res?,
        _ = cancel_rx.changed() => {
            return Err(MediaProtocolError::Cancelled);
        }
    };
    let submit_resp_json = match submit_payload {
        PluginHttpPayload::Binary { bytes, mime_type } => {
            let output = MediaOutput {
                kind: req.kind.clone(),
                url: String::new(),
                b64_json: BASE64_STD.encode(&bytes),
                mime_type,
                width: 0,
                height: 0,
                duration_ms: 0,
            };
            return Ok(MediaGenerationResult {
                direct: true,
                provider_request_id: String::new(),
                outputs: vec![output],
            });
        }
        PluginHttpPayload::Json(val) => val,
    };
    let submit_outcome = plugin.parse_submit_response(&submit_resp_json)?;

    if !submit_outcome.provider_request_id.trim().is_empty() {
        on_submitted(submit_outcome.provider_request_id.clone()).await?;
    }

    match submit_outcome.status.as_str() {
        "succeeded" => {
            let mut outputs = submit_outcome.outputs;
            if outputs.is_empty() && !submit_outcome.provider_request_id.is_empty() {
                outputs = maybe_fetch_result_endpoint(
                    client,
                    &plugin,
                    req,
                    &submit_outcome.provider_request_id,
                    cancel_rx,
                    delay_unit,
                )
                .await?;
            }
            return Ok(MediaGenerationResult {
                direct: true,
                provider_request_id: submit_outcome.provider_request_id,
                outputs,
            });
        }
        "failed" => {
            return Err(MediaProtocolError::UpstreamFailed(
                submit_outcome
                    .error
                    .unwrap_or_else(|| "上游提交生成任务失败".to_string()),
            ));
        }
        _ => {}
    }

    poll_media_generation(
        client, &plugin, req, submit_outcome.provider_request_id, on_progress, cancel_rx, delay_unit,
    )
    .await
}

async fn poll_media_generation<FProg, FutProg>(
    client: &SafeHttpClient,
    plugin: &ProtocolPlugin,
    req: &MediaGenerateRequest,
    provider_request_id: String,
    mut on_progress: FProg,
    cancel_rx: &mut watch::Receiver<bool>,
    delay_unit: Duration,
) -> Result<MediaGenerationResult, MediaProtocolError>
where
    FProg: FnMut(String, i64) -> FutProg,
    FutProg: std::future::Future<Output = ()>,
{
    if provider_request_id.trim().is_empty() {
        return Err(MediaProtocolError::ReceiptUnavailable);
    }
    let mut backoff_secs = 1u64;
    let mut consecutive_poll_errors = 0usize;

    for attempt in 0..MAX_POLL_ATTEMPTS {
        sleep_or_cancel(delay_unit.saturating_mul(backoff_secs as u32), cancel_rx).await?;

        let poll_ctx = json!({
            "kind": req.kind,
            "model": req.model,
            "providerRequestId": provider_request_id,
            "taskId": provider_request_id,
            "input": req.input,
            "attempt": attempt + 1,
        });
        let poll_http = plugin.build_poll_request(&poll_ctx)?;
        let poll_res = tokio::select! {
            res = send_plugin_request(
                client,
                &req.base_url,
                &req.api_key,
                &req.secret_key,
                plugin.auth_spec(),
                &poll_http,
                false,
                &req.extra_headers,
            ) => res,
            _ = cancel_rx.changed() => {
                return Err(MediaProtocolError::Cancelled);
            }
        };
        let poll_payload = match poll_res {
            Ok(payload) => {
                consecutive_poll_errors = 0;
                backoff_secs = (backoff_secs + 1).min(5);
                payload
            }
            Err(err) if is_retryable_media_error(&err) => {
                consecutive_poll_errors += 1;
                tracing::warn!(
                    provider_request_id = %provider_request_id,
                    attempt = attempt + 1,
                    consecutive_errors = consecutive_poll_errors,
                    "media poll transient error, retrying"
                );
                if consecutive_poll_errors >= MAX_CONSECUTIVE_POLL_ERRORS {
                    return Err(err);
                }
                backoff_secs = (backoff_secs + 2).min(10);
                continue;
            }
            Err(err) => return Err(err),
        };
        let poll_resp_json = match poll_payload {
            PluginHttpPayload::Json(val) => val,
            PluginHttpPayload::Binary { bytes, mime_type } => {
                let output = MediaOutput {
                    kind: req.kind.clone(),
                    url: String::new(),
                    b64_json: BASE64_STD.encode(&bytes),
                    mime_type,
                    width: 0,
                    height: 0,
                    duration_ms: 0,
                };
                return Ok(MediaGenerationResult {
                    direct: false,
                    provider_request_id,
                    outputs: vec![output],
                });
            }
        };
        let poll_outcome = plugin.parse_poll_response(&poll_resp_json)?;

        match poll_outcome.status.as_str() {
            "succeeded" => {
                let mut outputs = poll_outcome.outputs;
                if outputs.is_empty() && !provider_request_id.is_empty() {
                    outputs = maybe_fetch_result_endpoint(
                        client,
                        plugin,
                        req,
                        &provider_request_id,
                        cancel_rx,
                        delay_unit,
                    )
                    .await?;
                }
                return Ok(MediaGenerationResult {
                    direct: false,
                    provider_request_id,
                    outputs,
                });
            }
            "failed" => {
                return Err(MediaProtocolError::UpstreamFailed(
                    poll_outcome
                        .error
                        .unwrap_or_else(|| "上游异步生成失败".to_string()),
                ));
            }
            _ => {
                let stage = if poll_outcome.stage.is_empty() {
                    "polling".to_string()
                } else {
                    poll_outcome.stage
                };
                on_progress(stage, poll_outcome.progress.clamp(10, 95)).await;
            }
        }
    }

    Err(MediaProtocolError::PollTimeout)
}

async fn resolve_file_part_bytes(
    client: &SafeHttpClient,
    source: &str,
    declared_mime: &str,
) -> Result<(Vec<u8>, String), MediaProtocolError> {
    let trimmed = source.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest
            .split_once(',')
            .ok_or_else(|| PluginRuntimeError::InvalidOutput("无效的 data URL".to_string()))?;
        let mime = meta
            .split(';')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = BASE64_STD
            .decode(payload.trim())
            .map_err(|e| PluginRuntimeError::InvalidOutput(format!("data URL Base64 无效: {e}")))?;
        return Ok((bytes, mime));
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let (bytes, fetched_mime) = client
            .download_bytes_limited(trimmed, MAX_BINARY_MEDIA_BYTES)
            .await?;
        let mime = if !declared_mime.trim().is_empty() {
            declared_mime.trim().to_string()
        } else {
            fetched_mime.unwrap_or_else(|| "application/octet-stream".to_string())
        };
        return Ok((bytes, mime));
    }
    let bytes = BASE64_STD
        .decode(trimmed)
        .map_err(|e| PluginRuntimeError::InvalidOutput(format!("文件分片来源无效: {e}")))?;
    let mime = if declared_mime.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        declared_mime.trim().to_string()
    };
    Ok((bytes, mime))
}

#[allow(clippy::too_many_arguments)]
async fn maybe_fetch_result_endpoint(
    client: &SafeHttpClient,
    plugin: &crate::plugin_runtime::ProtocolPlugin,
    req: &MediaGenerateRequest,
    provider_request_id: &str,
    cancel_rx: &mut watch::Receiver<bool>,
    delay_unit: Duration,
) -> Result<Vec<MediaOutput>, MediaProtocolError> {
    let result_ctx = json!({
        "kind": req.kind,
        "model": req.model,
        "providerRequestId": provider_request_id,
        "taskId": provider_request_id,
        "input": req.input,
    });
    let Some(result_req_res) = plugin.build_result_request(&result_ctx) else {
        return Ok(Vec::new());
    };
    let result_http = result_req_res?;
    let mut payload_opt = None;
    for attempt in 1..=MAX_RESULT_FETCH_ATTEMPTS {
        let fetch_res = tokio::select! {
            res = send_plugin_request(
                client,
                &req.base_url,
                &req.api_key,
                &req.secret_key,
                plugin.auth_spec(),
                &result_http,
                true,
                &req.extra_headers,
            ) => res,
            _ = cancel_rx.changed() => {
                return Err(MediaProtocolError::Cancelled);
            }
        };
        match fetch_res {
            Ok(p) => {
                payload_opt = Some(p);
                break;
            }
            Err(err) if is_retryable_media_error(&err) && attempt < MAX_RESULT_FETCH_ATTEMPTS => {
                tracing::warn!(
                    provider_request_id = %provider_request_id,
                    attempt,
                    "media result fetch transient error, retrying"
                );
                sleep_or_cancel(delay_unit.saturating_mul((attempt * 2) as u32), cancel_rx).await?;
            }
            Err(err) => return Err(err),
        }
    }
    let payload = payload_opt.ok_or(MediaProtocolError::PollTimeout)?;
    match payload {
        PluginHttpPayload::Binary { bytes, mime_type } => Ok(vec![MediaOutput {
            kind: req.kind.clone(),
            url: String::new(),
            b64_json: BASE64_STD.encode(&bytes),
            mime_type,
            width: 0,
            height: 0,
            duration_ms: 0,
        }]),
        PluginHttpPayload::Json(val) => {
            let parsed = plugin.parse_poll_response(&val)?;
            if !parsed.outputs.is_empty() {
                return Ok(parsed.outputs);
            }
            let fallback_url = val
                .get("url")
                .or_else(|| val.get("video_url"))
                .or_else(|| val.pointer("/data/0/url"))
                .or_else(|| val.pointer("/output/url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(u) = fallback_url {
                Ok(vec![MediaOutput {
                    kind: req.kind.clone(),
                    url: u.to_string(),
                    b64_json: String::new(),
                    mime_type: if req.kind == "video" {
                        "video/mp4".to_string()
                    } else if req.kind == "audio" {
                        "audio/mpeg".to_string()
                    } else {
                        "image/png".to_string()
                    },
                    width: 0,
                    height: 0,
                    duration_ms: 0,
                }])
            } else {
                Ok(Vec::new())
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_plugin_request(
    client: &SafeHttpClient,
    base_url: &str,
    api_key: &str,
    secret_key: &str,
    auth_spec: Option<&V2AuthSpec>,
    spec: &PluginHttpRequest,
    expect_binary: bool,
    extra_headers: &[(String, String)],
) -> Result<PluginHttpPayload, MediaProtocolError> {
    let mut auth_headers = BTreeMap::new();
    let mut auth_query = Vec::new();
    apply_v2_auth(auth_spec, api_key, secret_key, &mut auth_headers, &mut auth_query)?;

    let mut path = spec.path.clone();
    if !auth_query.is_empty() {
        let qs = auth_query
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    url::form_urlencoded::byte_serialize(k.as_bytes()).collect::<String>(),
                    url::form_urlencoded::byte_serialize(v.as_bytes()).collect::<String>(),
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        let sep = if path.contains('?') { '&' } else { '?' };
        path.push(sep);
        path.push_str(&qs);
    }

    let endpoint = channelurl::join(base_url, &path, "/v1");
    let method = Method::from_bytes(spec.method.trim().to_ascii_uppercase().as_bytes())
        .unwrap_or(Method::POST);

    let mut headers = HeaderMap::new();
    if !spec.multipart {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    for (k, v) in auth_headers.into_iter().chain(spec.headers.clone()) {
        if spec.multipart && k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            headers.insert(name, val);
        }
    }
    for (k, v) in extra_headers {
        let lower = k.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "host" | "content-length" | "transfer-encoding") {
            continue;
        }
        if spec.multipart && lower == "content-type" {
            continue;
        }
        if lower == "authorization" && headers.contains_key(reqwest::header::AUTHORIZATION) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.trim().as_bytes()),
            HeaderValue::from_str(v.trim()),
        ) {
            headers.entry(name).or_insert(val);
        }
    }

    let resp = if spec.multipart {
        let mut form = Form::new();
        if let Some(Value::Object(map)) = &spec.body {
            for (k, v) in map {
                let text = match v {
                    Value::Null => continue,
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                form = form.text(k.clone(), text);
            }
        }
        for file_part in &spec.files {
            let (bytes, mime) =
                resolve_file_part_bytes(client, &file_part.source, &file_part.mime_type).await?;
            let filename = if file_part.filename.trim().is_empty() {
                "upload.bin".to_string()
            } else {
                file_part.filename.trim().to_string()
            };
            let part = match Part::bytes(bytes.clone())
                .file_name(filename.clone())
                .mime_str(&mime)
            {
                Ok(p) => p,
                Err(_) => Part::bytes(bytes).file_name(filename),
            };
            form = form.part(file_part.field_name.clone(), part);
        }
        client.send_multipart(method, &endpoint, headers, form).await?
    } else {
        let body = match &spec.body {
            Some(val) if !val.is_null() => Some(
                serde_json::to_vec(val).map_err(|e| ProviderClientError::Parse(e.to_string()))?,
            ),
            _ => None,
        };
        let payload_ref = body.as_deref().unwrap_or(&[]);
        apply_v2_request_signing(
            auth_spec,
            api_key,
            secret_key,
            method.as_str(),
            &endpoint,
            &mut headers,
            payload_ref,
        )?;
        client.send_json(method, &endpoint, headers, body).await?
    };

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase())
        .unwrap_or_default();

    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(ProviderClientError::UpstreamStatus {
            status: status.as_u16(),
            message: text.chars().take(300).collect(),
        }
        .into());
    }

    let is_json = content_type == "application/json" || content_type.ends_with("+json");
    if expect_binary && !is_json {
        if let Some(cl) = resp.content_length()
            && cl > MAX_BINARY_MEDIA_BYTES as u64
        {
            return Err(ProviderClientError::PayloadTooLarge.into());
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(ProviderClientError::Http)?;
        if bytes.len() > MAX_BINARY_MEDIA_BYTES {
            return Err(ProviderClientError::PayloadTooLarge.into());
        }
        let mime_type = if content_type.is_empty() {
            "application/octet-stream".to_string()
        } else {
            content_type
        };
        return Ok(PluginHttpPayload::Binary {
            bytes: bytes.to_vec(),
            mime_type,
        });
    }

    let text = resp.text().await.unwrap_or_default();
    let parsed = serde_json::from_str(&text)
        .map_err(|e| ProviderClientError::Parse(format!("上游非 JSON 响应: {e}")))?;
    Ok(PluginHttpPayload::Json(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{OutboundError, OutboundPolicy};
    use crate::plugin_runtime::{ProtocolEngine, ProtocolPlugin, ProtocolPluginManifest};
    use crate::plugin_v2::parse_v2_manifest_providers;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn registry_with_openai_videos() -> PluginRegistry {
        let raw = std::fs::read_to_string(
            "../../../plugin-packages/openai-videos/manifest.json",
        )
        .expect("openai-videos manifest should exist");
        let parsed = parse_v2_manifest_providers(&raw).unwrap();
        let (_provider_id, plugin_name, spec) = parsed.into_iter().next().unwrap();
        let registry = PluginRegistry::with_builtins();
        registry.register(ProtocolPlugin {
            manifest: ProtocolPluginManifest {
                id: "openai-videos".to_string(),
                name: plugin_name,
                version: "2.0.3".to_string(),
                kind: "video".to_string(),
                entry: "declarative".to_string(),
                builtin: true,
            },
            engine: ProtocolEngine::DeclarativeV2(Box::new(spec)),
            raw_manifest: None,
        });
        registry
    }

    async fn read_http_request_head(stream: &mut tokio::net::TcpStream) -> String {
        let mut buf = vec![0u8; 4096];
        let mut collected = Vec::new();
        loop {
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            collected.extend_from_slice(&buf[..n]);
            if collected.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&collected).to_string()
    }

    async fn write_http_response(
        stream: &mut tokio::net::TcpStream,
        status: &str,
        content_type: &str,
        body: &[u8],
    ) {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(body).await;
        let _ = stream.flush().await;
    }

    #[test]
    fn is_retryable_media_error_classifies_transient_vs_permanent() {
        for status in [408, 429, 500, 502, 503, 504] {
            let err = MediaProtocolError::Client(ProviderClientError::UpstreamStatus {
                status,
                message: "temp".to_string(),
            });
            assert!(is_retryable_media_error(&err), "status {status} should retry");
        }
        for status in [400, 401, 403, 404, 422] {
            let err = MediaProtocolError::Client(ProviderClientError::UpstreamStatus {
                status,
                message: "perm".to_string(),
            });
            assert!(
                !is_retryable_media_error(&err),
                "status {status} should not retry"
            );
        }
        assert!(is_retryable_media_error(&MediaProtocolError::Client(
            ProviderClientError::Outbound(OutboundError::InvalidUrl("dns".to_string()))
        )));
        assert!(!is_retryable_media_error(&MediaProtocolError::Cancelled));
        assert!(!is_retryable_media_error(&MediaProtocolError::PollTimeout));
    }

    #[tokio::test]
    async fn execute_media_generation_recovers_from_transient_poll_drop_and_502() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let poll_count = Arc::new(AtomicUsize::new(0));
        let content_count = Arc::new(AtomicUsize::new(0));
        let poll_c = Arc::clone(&poll_count);
        let content_c = Arc::clone(&content_count);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let head = read_http_request_head(&mut stream).await;
                let first_line = head.lines().next().unwrap_or_default();
                if first_line.starts_with("POST /v1/videos ") {
                    let body = br#"{"id":"task_retry_1","status":"queued"}"#;
                    write_http_response(&mut stream, "200 OK", "application/json", body).await;
                } else if first_line.starts_with("GET /v1/videos/task_retry_1/content ") {
                    let n = content_c.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        write_http_response(
                            &mut stream,
                            "503 Service Unavailable",
                            "application/json",
                            br#"{"error":"busy"}"#,
                        )
                        .await;
                    } else {
                        write_http_response(
                            &mut stream,
                            "200 OK",
                            "video/mp4",
                            b"\x00\x00\x00\x18ftypmp42test",
                        )
                        .await;
                    }
                } else if first_line.starts_with("GET /v1/videos/task_retry_1 ") {
                    let n = poll_c.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        // Drop socket without sending an HTTP response
                        drop(stream);
                    } else if n == 2 {
                        write_http_response(
                            &mut stream,
                            "502 Bad Gateway",
                            "application/json",
                            br#"{"error":"bad gateway"}"#,
                        )
                        .await;
                    } else {
                        write_http_response(
                            &mut stream,
                            "200 OK",
                            "application/json",
                            br#"{"id":"task_retry_1","status":"completed"}"#,
                        )
                        .await;
                    }
                } else {
                    write_http_response(&mut stream, "404 Not Found", "text/plain", b"not found")
                        .await;
                }
            }
        });

        let client = SafeHttpClient::new(OutboundPolicy {
            allow_private_upstreams: true,
            allowed_private_hosts: Vec::new(),
        })
        .unwrap();
        let registry = registry_with_openai_videos();
        let req = MediaGenerateRequest {
            resume_provider_request_id: None,
            kind: "video".to_string(),
            base_url: format!("http://{addr}/v1"),
            api_key: "sk-test".to_string(),
            secret_key: String::new(),
            model: "seedance-2.0".to_string(),
            prompt: "test prompt".to_string(),
            input: json!({ "referenceImages": [], "referenceVideos": [], "referenceAudios": [] }),
            plugin_id: Some("openai-videos".to_string()),
            extra_headers: Vec::new(),
        };
        let (_tx, mut rx) = watch::channel(false);
        let result = execute_media_generation_with_delay_unit(
            &client,
            &registry,
            &req,
            |_| async { Ok(()) },
            |_, _| async {},
            &mut rx,
            Duration::from_millis(10),
        )
        .await
        .expect("should recover from socket drop, 502 poll, and 503 content fetch");

        assert_eq!(result.provider_request_id, "task_retry_1");
        assert_eq!(result.outputs.len(), 1);
        assert!(!result.outputs[0].b64_json.is_empty());
        assert_eq!(poll_count.load(Ordering::SeqCst), 3);
        assert_eq!(content_count.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn execute_media_generation_fails_fast_on_non_retryable_401() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let poll_count = Arc::new(AtomicUsize::new(0));
        let poll_c = Arc::clone(&poll_count);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let head = read_http_request_head(&mut stream).await;
                let first_line = head.lines().next().unwrap_or_default();
                if first_line.starts_with("POST /v1/videos ") {
                    write_http_response(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"id":"task_401","status":"queued"}"#,
                    )
                    .await;
                } else if first_line.starts_with("GET /v1/videos/task_401 ") {
                    poll_c.fetch_add(1, Ordering::SeqCst);
                    write_http_response(
                        &mut stream,
                        "401 Unauthorized",
                        "application/json",
                        br#"{"error":{"message":"invalid key"}}"#,
                    )
                    .await;
                } else {
                    write_http_response(&mut stream, "404 Not Found", "text/plain", b"not found")
                        .await;
                }
            }
        });

        let client = SafeHttpClient::new(OutboundPolicy {
            allow_private_upstreams: true,
            allowed_private_hosts: Vec::new(),
        })
        .unwrap();
        let registry = registry_with_openai_videos();
        let req = MediaGenerateRequest {
            resume_provider_request_id: None,
            kind: "video".to_string(),
            base_url: format!("http://{addr}/v1"),
            api_key: "sk-bad".to_string(),
            secret_key: String::new(),
            model: "seedance-2.0".to_string(),
            prompt: "test prompt".to_string(),
            input: json!({ "referenceImages": [], "referenceVideos": [], "referenceAudios": [] }),
            plugin_id: Some("openai-videos".to_string()),
            extra_headers: Vec::new(),
        };
        let (_tx, mut rx) = watch::channel(false);
        let err = execute_media_generation_with_delay_unit(
            &client,
            &registry,
            &req,
            |_| async { Ok(()) },
            |_, _| async {},
            &mut rx,
            Duration::from_millis(10),
        )
        .await
        .expect_err("401 should fail immediately");

        assert!(matches!(
            err,
            MediaProtocolError::Client(ProviderClientError::UpstreamStatus { status: 401, .. })
        ));
        assert_eq!(poll_count.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
