//! 自定义渠道安全中转与模型目录接口（1:1 对齐 `backend/internal/handler/custom_proxy.go` 与 `channel_models.go`）：
//! - `ANY /api/ai/custom`（上限 32 MiB 请求体 / 64 MiB 媒体响应，SSE 滑动窗口脱敏 `apiKey`）
//! - `POST /api/ai/models`（通过 `SafeHttpClient` 与 `channelurl::join` 拉取模型目录）
//! - `POST /api/ai/request-urls`（统一返回后端实际拼接的目录与文本请求地址）

use crate::{ok, ApiError, ApiResult, AppState};
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
    routing::{any, post},
    Json,
};
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use beeftv_core::AppError;
use beeftv_providers::channelurl;
use beeftv_providers::client::{ProviderClientError, SafeHttpClient};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use url::Url;

const MAX_RELAY_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_RELAY_JSON_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_RELAY_BINARY_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_RELAY_ERROR_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_CUSTOM_HEADERS: usize = 32;

const BLOCKED_OUTBOUND_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-authenticate",
    "cookie",
    "set-cookie",
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "upgrade",
    "te",
    "trailer",
];

#[derive(Deserialize)]
struct EncodedChannelHeader {
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: String,
}

fn validate_upstream_url(raw: &str) -> Result<Url, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad_request("缺少 X-Canvas-Upstream-URL 请求头"));
    }
    let parsed =
        Url::parse(trimmed).map_err(|_| AppError::bad_request("自定义渠道目标地址无效"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(AppError::bad_request("自定义渠道目标地址仅支持 HTTP/HTTPS"));
    }
    Ok(parsed)
}

fn normalize_api_format(raw: &str) -> Result<&'static str, AppError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "openai" => Ok("openai"),
        "gemini" => Ok("gemini"),
        "claude" => Ok("claude"),
        other => Err(AppError::forbidden(format!(
            "不支持的自定义渠道格式: {other}"
        ))),
    }
}

fn parse_bearer_api_key(auth_header: Option<&str>) -> Result<String, AppError> {
    let Some(raw) = auth_header else {
        return Err(AppError::unauthorized("自定义渠道 API Key 缺失"));
    };
    let trimmed = raw.trim();
    let Some((scheme, key)) = trimmed.split_once(' ') else {
        return Err(AppError::unauthorized("自定义渠道 API Key 无效"));
    };
    let api_key = key.trim();
    if !scheme.eq_ignore_ascii_case("Bearer")
        || api_key.is_empty()
        || api_key.len() > 512
        || api_key.contains('\r')
        || api_key.contains('\n')
    {
        return Err(AppError::unauthorized("自定义渠道 API Key 无效"));
    }
    Ok(api_key.to_string())
}

fn is_blocked_outbound_header(name_lower: &str) -> bool {
    name_lower.starts_with("x-canvas-upstream-")
        || BLOCKED_OUTBOUND_HEADERS.contains(&name_lower)
}

fn decode_upstream_headers(raw_b64: &str) -> Result<Vec<(String, String)>, AppError> {
    let trimmed = raw_b64.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let decoded = BASE64_STD
        .decode(trimmed)
        .map_err(|_| AppError::bad_request("X-Canvas-Upstream-Headers Base64 无效"))?;
    let items: Vec<EncodedChannelHeader> = serde_json::from_slice(&decoded)
        .map_err(|_| AppError::bad_request("X-Canvas-Upstream-Headers JSON 无效"))?;
    if items.len() > MAX_CUSTOM_HEADERS {
        return Err(AppError::bad_request("自定义请求头数量超过上限"));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item.name.trim();
        let value = item.value.trim();
        if name.is_empty() || name.contains('\r') || name.contains('\n') {
            continue;
        }
        if value.contains('\r') || value.contains('\n') {
            return Err(AppError::bad_request("自定义请求头包含非法换行符"));
        }
        if is_blocked_outbound_header(&name.to_ascii_lowercase()) {
            continue;
        }
        out.push((name.to_string(), value.to_string()));
    }
    Ok(out)
}

fn apply_format_auth(headers: &mut reqwest::header::HeaderMap, api_format: &str, api_key: &str) {
    headers.remove(reqwest::header::AUTHORIZATION);
    headers.remove("x-api-key");
    headers.remove("x-goog-api-key");
    match api_format {
        "gemini" => {
            if let Ok(val) = reqwest::header::HeaderValue::from_str(api_key) {
                headers.insert("x-goog-api-key", val);
            }
        }
        "claude" => {
            if let Ok(val) = reqwest::header::HeaderValue::from_str(api_key) {
                headers.insert("x-api-key", val);
            }
            headers.insert(
                "anthropic-version",
                reqwest::header::HeaderValue::from_static("2023-06-01"),
            );
        }
        _ => {
            if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {api_key}")) {
                headers.insert(reqwest::header::AUTHORIZATION, val);
            }
        }
    }
}

fn is_video_content_path(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segs.len() >= 3
        && segs[segs.len() - 1].eq_ignore_ascii_case("content")
        && segs[segs.len() - 3].eq_ignore_ascii_case("videos")
}

fn allow_binary_response(path: &str) -> bool {
    path.ends_with("/audio/speech") || is_video_content_path(path)
}

fn media_type_of(headers: &reqwest::header::HeaderMap) -> String {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn map_client_error(err: ProviderClientError, default_msg: &str) -> AppError {
    match err {
        ProviderClientError::Outbound(e) => AppError::forbidden(format!("出站地址被拒绝: {e}")),
        ProviderClientError::PayloadTooLarge => AppError::new(502, "上游响应体超出大小上限"),
        _ => AppError::new(502, default_msg),
    }
}

fn redact_bytes(input: &[u8], secret: &str) -> Vec<u8> {
    if secret.is_empty() {
        return input.to_vec();
    }
    let needle = secret.as_bytes();
    let replacement = b"[REDACTED]";
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if i + needle.len() <= input.len() && &input[i..i + needle.len()] == needle {
            out.extend_from_slice(replacement);
            i += needle.len();
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

/// 滑动窗口 SSE 脱敏器，确保跨越 TCP 分片的 `apiKey` 也会被替换为 `[REDACTED]`。
struct RelayStreamRedactor {
    secret: Vec<u8>,
    pending: Vec<u8>,
}

impl RelayStreamRedactor {
    fn new(secret: String) -> Self {
        Self {
            secret: secret.into_bytes(),
            pending: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8], finalize: bool) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        if self.secret.is_empty() {
            return std::mem::take(&mut self.pending);
        }
        let secret_str_lossy = String::from_utf8_lossy(&self.secret).into_owned();
        self.pending = redact_bytes(&self.pending, &secret_str_lossy);
        if finalize {
            return std::mem::take(&mut self.pending);
        }
        let keep = prefix_suffix_overlap(&self.pending, &self.secret);
        let cut = self.pending.len().saturating_sub(keep);
        let emitted = self.pending[..cut].to_vec();
        self.pending.drain(..cut);
        emitted
    }
}

fn prefix_suffix_overlap(data: &[u8], secret: &[u8]) -> usize {
    if secret.len() <= 1 || data.is_empty() {
        return 0;
    }
    let limit = (secret.len() - 1).min(data.len());
    for len in (1..=limit).rev() {
        if data[data.len() - len..] == secret[..len] {
            return len;
        }
    }
    0
}

async fn read_limited_response_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, AppError> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        return Err(AppError::new(502, "上游响应体超出大小上限"));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| AppError::new(502, "读取上游响应失败"))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AppError::new(502, "上游响应体超出大小上限"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn proxy_custom_relay(
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let target = validate_upstream_url(
        headers
            .get("x-canvas-upstream-url")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
    )?;
    let api_format = normalize_api_format(
        headers
            .get("x-canvas-upstream-format")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("openai"),
    )?;
    let api_key = parse_bearer_api_key(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()),
    )?;
    let custom_headers = decode_upstream_headers(
        headers
            .get("x-canvas-upstream-headers")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
    )?;

    if method == Method::GET && !body.is_empty() {
        return Err(AppError::bad_request("模型列表请求不允许携带请求体").into());
    }

    let mut out_headers = reqwest::header::HeaderMap::new();
    if let Some(ct) = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
        && let Ok(val) = reqwest::header::HeaderValue::from_str(ct)
    {
        out_headers.insert(reqwest::header::CONTENT_TYPE, val);
    }
    let wants_sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().contains("text/event-stream"));
    out_headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static(if wants_sse {
            "text/event-stream"
        } else {
            "application/json"
        }),
    );
    for (k, v) in custom_headers {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(&v),
        ) {
            out_headers.insert(name, val);
        }
    }
    apply_format_auth(&mut out_headers, api_format, &api_key);

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| AppError::bad_request("不支持的 HTTP 方法"))?;
    let payload = if body.is_empty() {
        None
    } else {
        Some(body.to_vec())
    };

    let client = SafeHttpClient::from_env()
        .map_err(|e| map_client_error(e, "自定义渠道客户端初始化失败"))?;
    let resp = client
        .send_json(req_method, target.as_str(), out_headers, payload)
        .await
        .map_err(|e| map_client_error(e, "自定义渠道上游连接失败"))?;

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let media_type = media_type_of(resp.headers());
    let is_json = media_type == "application/json" || media_type.ends_with("+json");

    if !status.is_success() {
        let raw = read_limited_response_bytes(resp, MAX_RELAY_ERROR_RESPONSE_BYTES).await?;
        let redacted = redact_bytes(&raw, &api_key);
        if is_json && serde_json::from_slice::<Value>(&redacted).is_ok() {
            return Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body(Body::from(redacted))
                .map_err(|e| AppError::internal(e).into());
        }
        let msg = String::from_utf8_lossy(&redacted).trim().to_string();
        return Err(AppError::new(
            status.as_u16(),
            if msg.is_empty() {
                format!("上游请求失败: HTTP {}", status.as_u16())
            } else {
                msg
            },
        )
        .into());
    }

    if media_type == "text/event-stream" {
        let body_stream = futures::stream::unfold(
            (resp.bytes_stream(), RelayStreamRedactor::new(api_key), 0usize, false),
            |(mut s, mut r, mut total, finished)| async move {
                if finished {
                    return None;
                }
                match s.next().await {
                    Some(Ok(chunk)) => {
                        if total >= MAX_RELAY_JSON_RESPONSE_BYTES {
                            return None;
                        }
                        let take = (MAX_RELAY_JSON_RESPONSE_BYTES - total).min(chunk.len());
                        total += take;
                        let out = r.push(&chunk[..take], false);
                        Some((Ok::<Bytes, std::io::Error>(Bytes::from(out)), (s, r, total, false)))
                    }
                    Some(Err(_)) | None => {
                        let tail = r.push(&[], true);
                        if tail.is_empty() {
                            None
                        } else {
                            Some((Ok::<Bytes, std::io::Error>(Bytes::from(tail)), (s, r, total, true)))
                        }
                    }
                }
            },
        );

        return Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(HeaderName::from_static("x-accel-buffering"), HeaderValue::from_static("no"))
            .body(Body::from_stream(body_stream))
            .map_err(|e| AppError::internal(e).into());
    }

    if allow_binary_response(target.path())
        && (media_type.starts_with("audio/")
            || media_type.starts_with("video/")
            || media_type == "application/octet-stream")
    {
        let raw = read_limited_response_bytes(resp, MAX_RELAY_BINARY_RESPONSE_BYTES).await?;
        let ct_val = HeaderValue::from_str(&media_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
        return Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, ct_val)
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(Body::from(raw))
            .map_err(|e| AppError::internal(e).into());
    }

    if !is_json {
        return Err(AppError::new(502, "自定义渠道上游返回了不支持的内容类型").into());
    }

    let raw = read_limited_response_bytes(resp, MAX_RELAY_JSON_RESPONSE_BYTES).await?;
    if serde_json::from_slice::<Value>(&raw).is_err() {
        return Err(AppError::new(502, "自定义渠道上游返回无效 JSON").into());
    }
    let redacted = redact_bytes(&raw, &api_key);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(redacted))
        .map_err(|e| AppError::internal(e).into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChannelModelsRequest {
    #[serde(default)]
    credential_ref: String,
    #[serde(default)]
    channel_id: String,
    #[serde(default)]
    has_headers: bool,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    api_format: String,
    #[serde(default)]
    headers: Vec<EncodedChannelHeader>,
}

fn catalog_url_for(base_url: &str, api_format: &str) -> String {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match api_format.trim().to_ascii_lowercase().as_str() {
        "gemini" => channelurl::join(trimmed, "/models", "/v1beta"),
        _ => channelurl::join(trimmed, "/models", "/v1"),
    }
}

fn resolve_catalog_credentials(
    dir: &std::path::Path, req: &mut ChannelModelsRequest,
) -> Result<(), AppError> {
    if req.channel_id.trim().is_empty() || (!req.api_key.trim().is_empty() && !req.has_headers) {
        return Ok(());
    }
    let stored = beeftv_core::model_config::load(dir)?;
    let channel = stored.config["channels"].as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(req.channel_id.as_str())))
        .ok_or_else(|| AppError::not_found("渠道未保存，请重新填写凭据"))?;
    let base = channel["baseUrl"].as_str().unwrap_or("").trim().trim_end_matches('/');
    let format = normalize_api_format(channel["apiFormat"].as_str().unwrap_or(""))?;
    // 仅允许原渠道主动拉取其固定目录，绝不把已保存凭据用于前端拼装的任意 URL。
    if base.is_empty() || base.contains(['?', '#', '@'])
        || base != req.base_url.trim().trim_end_matches('/')
        || format != normalize_api_format(&req.api_format)?
        || (!req.headers.is_empty() && req.api_key.trim().is_empty())
    {
        return Err(AppError::bad_request("渠道连接已变更，请重新填写凭据后拉取模型"));
    }
    req.base_url = base.to_owned();
    if req.api_key.trim().is_empty() {
        req.api_key = channel["apiKey"].as_str().unwrap_or("").to_owned();
    }
    if req.headers.is_empty() && channel["headers"].is_array() {
        req.headers = serde_json::from_value(channel["headers"].clone())
            .map_err(|_| AppError::bad_request("已保存的渠道请求头格式无效"))?;
    }
    Ok(())
}

async fn fetch_channel_models(
    State(state): State<AppState>,
    system: Option<axum::Extension<crate::access::SystemModels>>,
    Json(mut req): Json<ChannelModelsRequest>,
) -> ApiResult<Value> {
    let dir = system.map_or_else(|| state.db.data_dir().to_owned(), |axum::Extension(v)|v.0);
    if !req.credential_ref.is_empty() {
        return Err(AppError::bad_request("受管渠道请通过官方连接刷新模型目录").into());
    }
    resolve_catalog_credentials(&dir, &mut req)?;
    let api_format = normalize_api_format(&req.api_format)?;
    let catalog_url = catalog_url_for(&req.base_url, api_format);
    let target = validate_upstream_url(&catalog_url)?;
    let api_key = req.api_key.trim();
    if api_key.is_empty() || api_key.len() > 512 || api_key.contains('\r') || api_key.contains('\n')
    {
        return Err(AppError::bad_request("模型渠道 API Key 无效").into());
    }

    let mut out_headers = reqwest::header::HeaderMap::new();
    out_headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    for h in &req.headers {
        let name = h.name.trim();
        let value = h.value.trim();
        if name.is_empty()
            || name.contains('\r')
            || name.contains('\n')
            || value.contains('\r')
            || value.contains('\n')
            || is_blocked_outbound_header(&name.to_ascii_lowercase())
        {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            out_headers.insert(hn, hv);
        }
    }
    apply_format_auth(&mut out_headers, api_format, api_key);

    let client = SafeHttpClient::from_env()
        .map_err(|e| map_client_error(e, "模型目录客户端初始化失败"))?;
    let resp = client
        .send_json(reqwest::Method::GET, target.as_str(), out_headers, None)
        .await
        .map_err(|e| map_client_error(e, "模型目录上游连接失败"))?;

    let status = resp.status();
    let raw = read_limited_response_bytes(resp, 16 * 1024 * 1024).await?;
    let mut redacted = redact_bytes(&raw, api_key);
    for header in &req.headers {
        if !header.value.trim().is_empty() {
            redacted = redact_bytes(&redacted, header.value.trim());
        }
    }
    if !status.is_success() {
        let msg = String::from_utf8_lossy(&redacted).trim().to_string();
        return Err(AppError::new(
            status.as_u16(),
            if msg.is_empty() {
                format!("拉取模型目录失败: HTTP {}", status.as_u16())
            } else {
                msg
            },
        )
        .into());
    }

    let parsed: Value = serde_json::from_slice(&redacted)
        .map_err(|_| AppError::new(502, "模型目录上游返回无效 JSON"))?;
    let mut models = Vec::new();
    if let Some(items) = parsed.get("data").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let display_name = item
                    .get("display_name")
                    .or_else(|| item.get("displayName"))
                    .and_then(Value::as_str)
                    .unwrap_or(id);
                let mut record = json!({
                    "id": id,
                    "displayName": display_name,
                });
                for (raw, public) in [("supported_endpoint_types", "supportedEndpointTypes"),
                    ("model_type", "modelType"), ("video_pricing", "videoPricing"),
                    ("video_capabilities", "videoCapabilities"), ("image_capabilities", "imageCapabilities"),
                    ("video_capabilities_version", "videoCapabilitiesVersion"),
                    ("image_capabilities_version", "imageCapabilitiesVersion")] {
                    if let Some(value) = item.get(raw).or_else(|| item.get(public)) {
                        record[public] = value.clone();
                    }
                }
                beeftv_core::model_config::hide(&mut record);
                models.push(record);
            }
        }
    } else if let Some(items) = parsed.get("models").and_then(Value::as_array) {
        for item in items {
            if let Some(raw_name) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                let display_name = item
                    .get("displayName")
                    .or_else(|| item.get("display_name"))
                    .and_then(Value::as_str)
                    .unwrap_or(id);
                models.push(json!({
                    "id": id,
                    "displayName": display_name,
                }));
            }
        }
    }

    Ok(ok(json!({ "models": models })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChannelRequestUrlsInput {
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_format: String,
    #[serde(default)]
    protocols: Vec<String>,
}

async fn get_channel_request_urls(Json(req): Json<ChannelRequestUrlsInput>) -> ApiResult<Value> {
    if req.protocols.len() > 32 {
        return Err(AppError::bad_request("protocols 数量超过上限").into());
    }
    let base = req.base_url.trim();
    if base.is_empty() {
        return Ok(ok(json!({ "catalog": "", "text": {} })));
    }
    let fmt = req.api_format.trim().to_ascii_lowercase();
    let catalog = match fmt.as_str() {
        "gemini" | "claude" | "openai" | "" => catalog_url_for(base, &fmt),
        _ => String::new(),
    };
    let mut text = BTreeMap::new();
    for proto in &req.protocols {
        let p = proto.trim().to_ascii_lowercase();
        if p.is_empty() && fmt == "gemini" {
            continue;
        }
        let url = match p.as_str() {
            "responses" | "openai-responses" => channelurl::join(base, "/responses", "/v1"),
            "anthropic" | "claude" | "messages" => channelurl::join(base, "/messages", "/v1"),
            "gemini" => channelurl::join(base, "/models", "/v1beta"),
            _ if fmt == "claude" => channelurl::join(base, "/messages", "/v1"),
            _ => channelurl::join(base, "/chat/completions", "/v1"),
        };
        text.insert(proto.clone(), url);
    }
    Ok(ok(json!({ "catalog": catalog, "text": text })))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .any(
            "/ai/custom",
            any(proxy_custom_relay).layer(DefaultBodyLimit::max(MAX_RELAY_REQUEST_BYTES)),
        )
        .route("/ai/models", post(fetch_channel_models))
        .route("/ai/request-urls", post(get_channel_request_urls))
}
