//! 只负责一次助手模型请求。模型能返回工具参数，权限校验和多轮调度仍由宿主执行。
mod decoder;
mod protocol;
pub use protocol::{AssistantInputError, check_assistant_inputs, stream_assistant_protocol};
#[cfg(test)]
mod tests;

use super::{
    ChatCompletionResponse, ChatToolCall, ProviderClientError as Error, SafeHttpClient, channelurl,
    validate_json_keys,
};
use reqwest::{
    Method,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::Serialize;
use serde_json::Value;
use std::{future::Future, io};
use url::Url;

const BODY_LIMIT: usize = 64 << 20;
const RESPONSE_LIMIT: usize = 16 << 20;
const MESSAGE_LIMIT: usize = 2 << 20;
const ARGUMENT_LIMIT: usize = 256 << 10;
const CALL_LIMIT: usize = 32;

fn malformed() -> Error {
    Error::Parse("助手响应不完整或工具参数无效，未执行工具".into())
}

#[derive(Serialize)]
pub(super) struct Request<'a> {
    model: &'a str,
    messages: &'a [Value],
    #[serde(skip_serializing_if = "<[Value]>::is_empty")]
    tools: &'a [Value],
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

struct Limited(Vec<u8>);
impl io::Write for Limited {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.len().saturating_add(buf.len()) > BODY_LIMIT {
            return Err(io::Error::other("助手请求过大"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> Request<'a> {
    pub(super) fn new(
        model: &'a str,
        messages: &'a [Value],
        tools: &'a [Value],
        temperature: Option<f32>,
        stream: bool,
    ) -> Self {
        Self {
            model,
            messages,
            tools,
            tool_choice: (!tools.is_empty()).then_some("auto"),
            stream,
            temperature,
        }
    }

    pub(super) async fn send<F, Fut>(
        self,
        client: &SafeHttpClient,
        base_url: &str,
        api_key: &str,
        on_delta: F,
    ) -> Result<ChatCompletionResponse, Error>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<(), Error>>,
    {
        if self.messages.is_empty()
            || self.messages.len() > 512
            || self.tools.len() > 256
            || self.model.len() > 1024
        {
            return Err(Error::PayloadTooLarge);
        }
        let endpoint = channelurl::join(base_url, "/chat/completions", "/v1");
        let url = Url::parse(&endpoint).map_err(|_| Error::InvalidRedirect)?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.host().is_none()
            || url.fragment().is_some()
            || url.query().is_some()
        {
            return Err(Error::InvalidRedirect);
        }
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let secret = api_key.trim();
        if !secret.is_empty() {
            let mut auth = HeaderValue::from_str(&format!("Bearer {secret}"))
                .map_err(|_| Error::Parse("助手渠道凭据格式无效".into()))?;
            auth.set_sensitive(true);
            headers.insert(AUTHORIZATION, auth);
        }
        let mut body = Limited(Vec::new());
        serde_json::to_writer(&mut body, &self).map_err(|_| Error::PayloadTooLarge)?;
        crate::evidence::parsed(crate::evidence::Kind::Create, async {
            let mut response = client
                .for_origin(&endpoint)?
                .send_json(Method::POST, &endpoint, headers, Some(body.0))
                .await
                .map_err(|e| match e {
                    Error::Http(cause) => Error::Http(cause.without_url()),
                    other => other,
                })?;
            if !response.status().is_success() {
                return Err(Error::UpstreamStatus {
                    status: response.status().as_u16(),
                    message: "模型渠道未完成助手请求".into(),
                });
            }
            if response
                .content_length()
                .is_some_and(|n| n > RESPONSE_LIMIT as u64)
            {
                return Err(Error::PayloadTooLarge);
            }
            let sse = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.to_ascii_lowercase().starts_with("text/event-stream"));
            let mut reader = Reader::new(sse, self.tools, secret, on_delta);
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| Error::Http(e.without_url()))?
            {
                if reader.push(&chunk).await? {
                    break;
                }
            }
            reader.finish().await
        })
        .await
    }
}

pub async fn stream_assistant<F, Fut>(
    client: &SafeHttpClient,
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[Value],
    tools: &[Value],
    on_delta: F,
) -> Result<ChatCompletionResponse, Error>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    Request::new(model, messages, tools, Some(0.7), true)
        .send(client, base_url, api_key, on_delta)
        .await
}

// 只在完整 SSE 行边界解码 UTF-8。一个事件可以有多条 data 行，并兼容未标注 SSE 的网关。
struct Reader<'a, F> {
    decoder: decoder::Decoder<'a>,
    on_delta: F,
    sse: bool,
    total: usize,
    line: Vec<u8>,
    event: String,
}

impl<'a, F, Fut> Reader<'a, F>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    fn new(sse: bool, tools: &'a [Value], secret: &'a str, on_delta: F) -> Self {
        Self {
            decoder: decoder::Decoder::new(tools, secret),
            on_delta,
            sse,
            total: 0,
            line: Vec::new(),
            event: String::new(),
        }
    }
    async fn push(&mut self, bytes: &[u8]) -> Result<bool, Error> {
        self.total = self.total.saturating_add(bytes.len());
        if self.total > RESPONSE_LIMIT {
            return Err(Error::PayloadTooLarge);
        }
        if !self.sse {
            self.line.extend_from_slice(bytes);
            let head = self.line.trim_ascii_start();
            if !(head.starts_with(b"data:")
                || head.starts_with(b"event:")
                || head.starts_with(b":"))
            {
                return Ok(false);
            }
            self.sse = true;
            let first = std::mem::take(&mut self.line);
            return self.lines(&first).await;
        }
        self.lines(bytes).await
    }
    async fn lines(&mut self, bytes: &[u8]) -> Result<bool, Error> {
        for segment in bytes.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(segment);
            if self.line.len() + self.event.len() > MESSAGE_LIMIT {
                return Err(Error::PayloadTooLarge);
            }
            if segment.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                if self.line(&line).await? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    async fn flush_event(&mut self) -> Result<(), Error> {
        let event = std::mem::take(&mut self.event);
        let delta = self.decoder.consume(event.as_bytes(), true)?;
        if !delta.is_empty() {
            (self.on_delta)(delta).await?
        }
        Ok(())
    }
    async fn line(&mut self, line: &[u8]) -> Result<bool, Error> {
        let line = std::str::from_utf8(line).map_err(|_| malformed())?.trim();
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim_start();
            // 部分兼容服务只用一个换行分隔完整对象。保留标准多行 SSE 的 JSON 片段。
            if self.event.ends_with('}') && (data.starts_with('{') || data == "[DONE]") {
                self.flush_event().await?;
                if self.decoder.done {
                    return Ok(true);
                }
            }
            if !self.event.is_empty() {
                self.event.push('\n')
            }
            self.event.push_str(data);
        } else if line
            .strip_prefix("event:")
            .is_some_and(|event| event.trim() == "error")
        {
            return Err(malformed());
        } else if line.is_empty() && !self.event.is_empty() {
            self.flush_event().await?;
        }
        Ok(self.decoder.done)
    }
    async fn finish(mut self) -> Result<ChatCompletionResponse, Error> {
        if self.sse {
            let remaining = std::mem::take(&mut self.line);
            if !self.decoder.done && !self.line(&remaining).await? {
                self.line(b"").await?;
            }
        } else {
            let delta = self.decoder.consume(&self.line, false)?;
            if !delta.is_empty() {
                (self.on_delta)(delta).await?
            }
        }
        let (answer, tail) = self.decoder.finish()?;
        if !tail.is_empty() {
            (self.on_delta)(tail).await?
        }
        Ok(answer)
    }
}
