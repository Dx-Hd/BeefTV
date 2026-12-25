//! 图片与视频异步任务执行协议（统一驱动 QuickJS 插件与纯 Rust `beeftv.plugin/v2` 声明式协议）。

use crate::channelurl;
use crate::client::{ProviderClientError, SafeHttpClient};
use crate::plugin_runtime::{
    MediaOutput, PluginHttpRequest, PluginRegistry, PluginRuntimeError,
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

const MAX_POLL_ATTEMPTS: usize = 120;
const MAX_BINARY_MEDIA_BYTES: usize = 64 * 1024 * 1024;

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
    #[error("任务已取消")]
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct MediaGenerateRequest {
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
    pub provider_request_id: String,
    pub outputs: Vec<MediaOutput>,
}

pub async fn execute_media_generation<FSub, FutSub, FProg, FutProg>(
    client: &SafeHttpClient,
    registry: &PluginRegistry,
    req: &MediaGenerateRequest,
    mut on_submitted: FSub,
    mut on_progress: FProg,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<MediaGenerationResult, MediaProtocolError>
where
    FSub: FnMut(String) -> FutSub,
    FutSub: std::future::Future<Output = ()>,
    FProg: FnMut(String, i64) -> FutProg,
    FutProg: std::future::Future<Output = ()>,
{
    if *cancel_rx.borrow() {
        return Err(MediaProtocolError::Cancelled);
    }

    let plugin_id = req
        .plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if req.kind.eq_ignore_ascii_case("video") {
                "async-video-generic"
            } else {
                "openai-images"
            }
        });

    let plugin = registry
        .get(plugin_id)
        .ok_or_else(|| PluginRuntimeError::NotFound(plugin_id.to_string()))?;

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
                provider_request_id: String::new(),
                outputs: vec![output],
            });
        }
        PluginHttpPayload::Json(val) => val,
    };
    let submit_outcome = plugin.parse_submit_response(&submit_resp_json)?;

    if !submit_outcome.provider_request_id.is_empty() {
        on_submitted(submit_outcome.provider_request_id.clone()).await;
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
                )
                .await?;
            }
            return Ok(MediaGenerationResult {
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

    let provider_request_id = submit_outcome.provider_request_id;
    let mut backoff_secs = 1u64;

    for attempt in 0..MAX_POLL_ATTEMPTS {
        if *cancel_rx.borrow() {
            return Err(MediaProtocolError::Cancelled);
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(MediaProtocolError::Cancelled);
                }
            }
        }
        backoff_secs = (backoff_secs + 1).min(5);

        let poll_ctx = json!({
            "kind": req.kind,
            "model": req.model,
            "providerRequestId": provider_request_id,
            "taskId": provider_request_id,
            "input": req.input,
            "attempt": attempt + 1,
        });
        let poll_http = plugin.build_poll_request(&poll_ctx)?;
        let poll_payload = tokio::select! {
            res = send_plugin_request(
                client,
                &req.base_url,
                &req.api_key,
                &req.secret_key,
                plugin.auth_spec(),
                &poll_http,
                false,
                &req.extra_headers,
            ) => res?,
            _ = cancel_rx.changed() => {
                return Err(MediaProtocolError::Cancelled);
            }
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
                        &plugin,
                        req,
                        &provider_request_id,
                        cancel_rx,
                    )
                    .await?;
                }
                return Ok(MediaGenerationResult {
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

async fn maybe_fetch_result_endpoint(
    client: &SafeHttpClient,
    plugin: &crate::plugin_runtime::ProtocolPlugin,
    req: &MediaGenerateRequest,
    provider_request_id: &str,
    cancel_rx: &mut watch::Receiver<bool>,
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
    let payload = tokio::select! {
        res = send_plugin_request(
            client,
            &req.base_url,
            &req.api_key,
            &req.secret_key,
            plugin.auth_spec(),
            &result_http,
            true,
            &req.extra_headers,
        ) => res?,
        _ = cancel_rx.changed() => {
            return Err(MediaProtocolError::Cancelled);
        }
    };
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
