//! 安全出站 HTTP 客户端与 OpenAI 兼容流式文本生成协议实现。
//!
//! 关键安全约束：
//! - 每次请求与每次重定向前解析 DNS 并校验 `OutboundPolicy::validate_ip`，随后通过
//!   `Client::builder().resolve_to_addrs(...)` 绑定已校验 IP，彻底封堵 DNS Rebinding 窗口
//! - 禁用自动重定向，手动跟随最多 5 跳；跨 origin 重定向自动清除敏感凭据头
//! - SSE 流式解析缓冲原始字节直到 `b'\n'` 再做 UTF-8 解码，避免中文跨 TCP 分片产生 `U+FFFD` 乱码

use crate::channelurl;
use crate::outbound::{same_origin, OutboundError, OutboundPolicy};
use futures::StreamExt;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE, LOCATION,
};
use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::time::Duration;
use thiserror::Error;
use url::Url;

const MAX_REDIRECTS: usize = 5;


#[derive(Debug, Error)]
pub enum ProviderClientError {
    #[error("出站安全校验失败: {0}")]
    Outbound(#[from] OutboundError),
    #[error("网络请求失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("上游返回错误状态码 {status}: {message}")]
    UpstreamStatus { status: u16, message: String },
    #[error("重定向次数过多或目标地址无效")]
    InvalidRedirect,
    #[error("响应体超出最大允许长度")]
    PayloadTooLarge,
    #[error("解析上游响应失败: {0}")]
    Parse(String),
    #[error("任务已取消")]
    Cancelled,
}

#[derive(Clone)]
pub struct SafeHttpClient {
    policy: OutboundPolicy,
    fixed_origin: Option<Url>,
}

impl SafeHttpClient {
    pub fn from_env() -> Result<Self, ProviderClientError> {
        Self::new(OutboundPolicy::from_env())
    }

    pub fn new(policy: OutboundPolicy) -> Result<Self, ProviderClientError> {
        Ok(Self { policy, fixed_origin: None })
    }

    /// 受管渠道的授权仅限原服务。协议插件不能覆盖来源或跟随重定向。
    pub fn for_origin(&self, origin: &str) -> Result<Self, ProviderClientError> {
        let origin = Url::parse(origin).map_err(|_| ProviderClientError::InvalidRedirect)?;
        if self.fixed_origin.as_ref().is_some_and(|current| !same_origin(current, &origin)) {
            return Err(ProviderClientError::InvalidRedirect);
        }
        Ok(Self { policy: self.policy.clone(), fixed_origin: Some(origin) })
    }

    async fn validate_and_resolve(&self, url: &Url) -> Result<(String, Vec<SocketAddr>), ProviderClientError> {
        if self.fixed_origin.as_ref().is_some_and(|origin|
            !same_origin(origin,url) || !url.username().is_empty() || url.password().is_some()) {
            return Err(ProviderClientError::InvalidRedirect);
        }
        let scheme = url.scheme();
        if !matches!(scheme, "http" | "https") {
            return Err(OutboundError::InvalidUrl(url.to_string()).into());
        }
        let host = url
            .host_str()
            .ok_or_else(|| OutboundError::InvalidUrl(url.to_string()))?
            .to_string();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| OutboundError::InvalidUrl(url.to_string()))?;

        let addrs = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|_| OutboundError::InvalidUrl(host.clone()))?;
        let mut validated = Vec::new();
        for addr in addrs {
            self.policy.validate_ip(addr.ip(), &host)?;
            validated.push(addr);
        }
        if validated.is_empty() {
            return Err(OutboundError::InvalidUrl(host).into());
        }
        Ok((host, validated))
    }

    fn build_pinned_client(&self, host: &str, addrs: &[SocketAddr]) -> Result<Client, ProviderClientError> {
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(180));
        if host.parse::<std::net::IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(host, addrs);
        }
        Ok(builder.build()?)
    }

    /// 已签名的对象上传不允许重定向，避免跨域转发凭据或重复消费流。
    pub async fn put_object(
        &self,
        url: &Url,
        headers: HeaderMap,
        body: reqwest::Body,
    ) -> Result<Response, ProviderClientError> {
        let (host, addrs) = self.validate_and_resolve(url).await?;
        let response = self.build_pinned_client(&host, &addrs)?
            .put(url.clone())
            .headers(headers)
            .body(body)
            .send().await?;
        if response.status().is_redirection() {
            return Err(ProviderClientError::InvalidRedirect);
        }
        Ok(response)
    }

    /// 发送带安全校验、DNS Pinning 与跨 origin 凭据隔离的 HTTP 请求。
    pub async fn send_json(
        &self,
        method: Method,
        url_str: &str,
        mut headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ProviderClientError> {
        let mut current_url =
            Url::parse(url_str).map_err(|_| OutboundError::InvalidUrl(url_str.to_string()))?;
        let mut current_method = method;
        let mut current_body = body;

        for _ in 0..=MAX_REDIRECTS {
            let (host, addrs) = self.validate_and_resolve(&current_url).await?;
            let pinned_client = self.build_pinned_client(&host, &addrs)?;

            let mut req = pinned_client
                .request(current_method.clone(), current_url.clone())
                .headers(headers.clone());
            if let Some(ref payload) = current_body {
                req = req.body(payload.clone());
            }

            let resp = req.send().await?;
            let status = resp.status();

            if is_redirect(status) {
                if self.fixed_origin.is_some() {
                    return Err(ProviderClientError::InvalidRedirect);
                }
                let location = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(ProviderClientError::InvalidRedirect)?;
                let next_url = current_url
                    .join(location)
                    .map_err(|_| ProviderClientError::InvalidRedirect)?;

                if !same_origin(&current_url, &next_url) {
                    strip_sensitive_headers(&mut headers);
                }
                if matches!(
                    status,
                    StatusCode::SEE_OTHER | StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND
                ) {
                    current_method = Method::GET;
                    current_body = None;
                }
                current_url = next_url;
                continue;
            }

            return Ok(resp);
        }

        Err(ProviderClientError::InvalidRedirect)
    }

    /// 发送 multipart/form-data 请求（校验目标 IP 并通过 DNS Pinning 绑定，禁止无界重定向）。
    pub async fn send_multipart(
        &self,
        method: Method,
        url_str: &str,
        headers: HeaderMap,
        form: reqwest::multipart::Form,
    ) -> Result<Response, ProviderClientError> {
        let current_url =
            Url::parse(url_str).map_err(|_| OutboundError::InvalidUrl(url_str.to_string()))?;
        let (host, addrs) = self.validate_and_resolve(&current_url).await?;
        let pinned_client = self.build_pinned_client(&host, &addrs)?;
        let resp = pinned_client
            .request(method, current_url)
            .headers(headers)
            .multipart(form)
            .send()
            .await?;
        if is_redirect(resp.status()) {
            return Err(ProviderClientError::InvalidRedirect);
        }
        Ok(resp)
    }

    /// 安全下载远程媒体文件字节（受最大字节数上限约束，防 OOM）。
    pub async fn download_bytes_limited(
        &self,
        url_str: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, Option<String>), ProviderClientError> {
        let resp = self
            .send_json(Method::GET, url_str, HeaderMap::new(), None)
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(ProviderClientError::UpstreamStatus {
                status: status.as_u16(),
                message: format!("下载远程媒体失败: HTTP {status}"),
            });
        }
        let mime = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());
        if let Some(cl) = resp.content_length()
            && cl > max_bytes as u64
        {
            return Err(ProviderClientError::PayloadTooLarge);
        }

        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res?;
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(ProviderClientError::PayloadTooLarge);
            }
            out.extend_from_slice(&chunk);
        }
        Ok((out, mime))
    }
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

pub fn strip_sensitive_headers(headers: &mut HeaderMap) {
    // 自定义渠道可以用任意头名携带密钥，跨站仅保留内容协商和传输所需的通用字段。
    let remove: Vec<HeaderName> = headers.keys()
        .filter(|name| !matches!(name.as_str(), "content-type" | "accept" | "range" | "accept-encoding"))
        .cloned().collect();
    for name in remove {
        headers.remove(name);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct TextGenerationRequest {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f32>,
}

#[derive(Debug, Serialize)]
struct OpenAiChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamChunk {
    #[serde(default)]
    choices: Vec<OpenAiStreamChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiStreamChoice {
    #[serde(default)]
    delta: OpenAiDelta,
}

#[derive(Debug, Default, Deserialize)]
struct OpenAiDelta {
    #[serde(default)]
    content: Option<String>,
}

pub fn parse_openai_sse_line(line: &str) -> Result<Option<SseChunkAction>, ProviderClientError> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(None);
    }
    let Some(data) = trimmed.strip_prefix("data:") else {
        return Ok(None);
    };
    let payload = data.trim();
    if payload.is_empty() {
        return Ok(None);
    }
    if payload == "[DONE]" {
        return Ok(Some(SseChunkAction::Done));
    }
    let chunk: OpenAiStreamChunk = serde_json::from_str(payload)
        .map_err(|e| ProviderClientError::Parse(format!("JSON 解析失败: {e}")))?;
    let mut combined = String::new();
    for choice in chunk.choices {
        if let Some(content) = choice.delta.content {
            combined.push_str(&content);
        }
    }
    if combined.is_empty() {
        Ok(None)
    } else {
        Ok(Some(SseChunkAction::Delta(combined)))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SseChunkAction {
    Delta(String),
    Done,
}

/// 按原始字节缓冲切行后再做 UTF-8 解码，防止多字节中文跨 TCP 分片被损坏。
pub async fn consume_openai_sse_byte_chunks<S, E, F, Fut>(
    mut byte_stream: S,
    mut on_delta: F,
) -> Result<String, ProviderClientError>
where
    S: futures::Stream<Item = Result<Vec<u8>, E>> + Unpin,
    E: std::fmt::Display,
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), ProviderClientError>>,
{
    let mut full_text = String::new();
    let mut byte_buf: Vec<u8> = Vec::new();

    while let Some(chunk_res) = byte_stream.next().await {
        let bytes = chunk_res.map_err(|e| ProviderClientError::Parse(e.to_string()))?;
        byte_buf.extend_from_slice(&bytes);

        while let Some(newline_pos) = byte_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = byte_buf.drain(..=newline_pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);

            if let Some(action) = parse_openai_sse_line(&line)? {
                match action {
                    SseChunkAction::Delta(delta) => {
                        full_text.push_str(&delta);
                        on_delta(delta).await?;
                    }
                    SseChunkAction::Done => return Ok(full_text),
                }
            }
        }
    }

    if !byte_buf.is_empty() {
        let line = String::from_utf8_lossy(&byte_buf);
        if let Some(SseChunkAction::Delta(delta)) = parse_openai_sse_line(&line)? {
            full_text.push_str(&delta);
            on_delta(delta).await?;
        }
    }

    Ok(full_text)
}

pub async fn stream_openai_chat_completions<F, Fut>(
    client: &SafeHttpClient,
    req: &TextGenerationRequest,
    on_delta: F,
) -> Result<String, ProviderClientError>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), ProviderClientError>>,
{
    let endpoint = channelurl::join(&req.base_url, "/chat/completions", "/v1");
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if !req.api_key.trim().is_empty() {
        let bearer = format!("Bearer {}", req.api_key.trim());
        if let Ok(val) = HeaderValue::from_str(&bearer) {
            headers.insert(AUTHORIZATION, val);
        }
    }

    let body_struct = OpenAiChatRequest {
        model: &req.model,
        messages: &req.messages,
        stream: true,
        temperature: req.temperature,
    };
    let body_bytes =
        serde_json::to_vec(&body_struct).map_err(|e| ProviderClientError::Parse(e.to_string()))?;

    let resp = client
        .send_json(Method::POST, &endpoint, headers, Some(body_bytes))
        .await?;

    let status = resp.status();
    if !status.is_success() {
        let snippet = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect::<String>();
        return Err(ProviderClientError::UpstreamStatus {
            status: status.as_u16(),
            message: snippet,
        });
    }

    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if content_type.contains("application/json") {
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ProviderClientError::Parse(format!("解析文本响应 JSON 失败: {e}")))?;
        let text = match val.pointer("/choices/0/message/content") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(parts)) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        if !text.is_empty() {
            let mut cb = on_delta;
            cb(text.clone()).await?;
        }
        return Ok(text);
    }

    let byte_stream = resp
        .bytes_stream()
        .map(|item| item.map(|b| b.to_vec()));
    consume_openai_sse_byte_chunks(byte_stream, on_delta).await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct ChatCompletionResponse {
    pub content: String,
    pub tool_calls: Vec<ChatToolCall>,
}

/// 调用 OpenAI 兼容 `/chat/completions`（带 `tools` 定义，供 Durable Agent 多轮工具编排使用）。
pub async fn chat_completions_with_tools(
    client: &SafeHttpClient,
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[serde_json::Value],
    tools: &[serde_json::Value],
    temperature: Option<f32>,
) -> Result<ChatCompletionResponse, ProviderClientError> {
    let endpoint = channelurl::join(base_url, "/chat/completions", "/v1");
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if !api_key.trim().is_empty() {
        let bearer = format!("Bearer {}", api_key.trim());
        if let Ok(val) = HeaderValue::from_str(&bearer) {
            headers.insert(AUTHORIZATION, val);
        }
    }

    let mut payload = serde_json::json!({
        "model": model,
        "messages": messages,
        "stream": false,
    });
    if !tools.is_empty() {
        payload["tools"] = serde_json::Value::Array(tools.to_vec());
        payload["tool_choice"] = serde_json::Value::String("auto".to_string());
    }
    if let Some(temp) = temperature {
        payload["temperature"] = serde_json::json!(temp);
    }

    let body_bytes =
        serde_json::to_vec(&payload).map_err(|e| ProviderClientError::Parse(e.to_string()))?;
    let resp = client
        .send_json(Method::POST, &endpoint, headers, Some(body_bytes))
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(ProviderClientError::UpstreamStatus {
            status: status.as_u16(),
            message: text.chars().take(300).collect(),
        });
    }

    let parsed: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| ProviderClientError::Parse(format!("JSON 解析失败: {e}")))?;
    let msg = parsed
        .pointer("/choices/0/message")
        .ok_or_else(|| ProviderClientError::Parse("上游响应缺少 choices[0].message".to_string()))?;

    let content = match msg.get("content") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    };

    let mut tool_calls = Vec::new();
    if let Some(arr) = msg.get("tool_calls").and_then(serde_json::Value::as_array) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = item
                .pointer("/function/name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let arguments = match item.pointer("/function/arguments") {
                Some(serde_json::Value::String(s)) => {
                    serde_json::from_str(s).unwrap_or_else(|_| serde_json::json!({}))
                }
                Some(v @ serde_json::Value::Object(_)) => v.clone(),
                _ => serde_json::json!({}),
            };
            tool_calls.push(ChatToolCall {
                id,
                name,
                arguments,
            });
        }
    }

    Ok(ChatCompletionResponse {
        content,
        tool_calls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_provider_credentials_on_cross_origin_redirect() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
        headers.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_static("key-123"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert("x-custom-login", HeaderValue::from_static("private-header"));

        strip_sensitive_headers(&mut headers);
        assert!(headers.get(AUTHORIZATION).is_none());
        assert!(headers.get("x-api-key").is_none());
        assert!(headers.get("x-custom-login").is_none());
        assert!(headers.get(CONTENT_TYPE).is_some());
    }

    #[test]
    fn parses_openai_sse_lines() {
        assert_eq!(parse_openai_sse_line(": keep-alive").unwrap(), None);
        assert_eq!(
            parse_openai_sse_line(
                r#"data: {"choices":[{"delta":{"content":"第一场：雨夜"}}]}"#
            )
            .unwrap(),
            Some(SseChunkAction::Delta("第一场：雨夜".to_string()))
        );
        assert_eq!(
            parse_openai_sse_line("data: [DONE]").unwrap(),
            Some(SseChunkAction::Done)
        );
    }

    #[tokio::test]
    async fn sse_byte_buffer_handles_split_multibyte_utf8_without_corruption() {
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"第一场：雨夜天台\"}}]}\n\ndata: [DONE]\n";
        let bytes = full.as_bytes();
        // 刻意在多字节中文字符内部切分字节流
        let split_at = full.find("雨").unwrap() + 1;
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> = vec![
            Ok(bytes[..split_at].to_vec()),
            Ok(bytes[split_at..split_at + 2].to_vec()),
            Ok(bytes[split_at + 2..].to_vec()),
        ];
        let stream = futures::stream::iter(chunks);
        let result = consume_openai_sse_byte_chunks(stream, |_d| async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(result, "第一场：雨夜天台");
        assert!(!result.contains('\u{FFFD}'));
    }
}
