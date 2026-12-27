//! 文本请求只按选定的协议发送一次，向任务层交付可见正文和待处理工具调用。

mod payload;
mod response;

use crate::client::{ProviderClientError, SafeHttpClient};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::Value;
use std::future::Future;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Chat,
    Responses,
    Claude,
    Gemini,
}

impl Protocol {
    pub fn resolve(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            ""
            | "openai"
            | "chat"
            | "chat-completion"
            | "chat-completions"
            | "chat.completions"
            | "openai-chat-completions" => Some(Self::Chat),
            "openai-response" | "openai-responses" | "responses" => Some(Self::Responses),
            "claude-api" | "anthropic-messages" | "anthropic" | "claude" | "messages" => {
                Some(Self::Claude)
            }
            "gemini" | "google-gemini-generate-content" | "gemini-generate-content" => {
                Some(Self::Gemini)
            }
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct TextResult {
    pub text: String,
    pub tool_calls: Vec<Value>,
}

pub struct TextRequest {
    protocol: Protocol,
    url: String,
    headers: HeaderMap,
    body: Vec<u8>,
    pinned: bool,
    pub stream: bool,
}

impl TextRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        protocol_id: &str,
        base_url: &str,
        model: &str,
        api_key: &str,
        extra_headers: &[(String, String)],
        pinned: bool,
        prompt: &str,
        input: &Value,
    ) -> Result<Self, &'static str> {
        if pinned && protocol_id.trim().is_empty() {
            return Err("官方模型缺少已确认的文本协议");
        }
        let protocol =
            Protocol::resolve(protocol_id).ok_or("文本接口不受支持，请重新选择渠道协议")?;
        let mut headers = HeaderMap::new();
        if !pinned {
            for (key, value) in extra_headers {
                let name =
                    HeaderName::from_bytes(key.as_bytes()).map_err(|_| "渠道请求头名称无效")?;
                if matches!(
                    name.as_str(),
                    "authorization"
                        | "x-api-key"
                        | "x-goog-api-key"
                        | "anthropic-version"
                        | "proxy-authorization"
                        | "cookie"
                        | "host"
                        | "content-type"
                        | "content-length"
                        | "transfer-encoding"
                        | "connection"
                ) {
                    continue;
                }
                headers.insert(
                    name,
                    HeaderValue::from_str(value).map_err(|_| "渠道请求头内容无效")?,
                );
            }
        }
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if protocol == Protocol::Claude {
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        }
        if !api_key.trim().is_empty() {
            let (key, value) = match protocol {
                Protocol::Claude => ("x-api-key", api_key.to_owned()),
                Protocol::Gemini => ("x-goog-api-key", api_key.to_owned()),
                _ => ("authorization", format!("Bearer {api_key}")),
            };
            let mut secret = HeaderValue::from_str(&value).map_err(|_| "渠道密钥格式无效")?;
            secret.set_sensitive(true);
            headers.insert(key, secret);
        }
        let streaming =
            crate::capability::text_streaming(protocol, input.pointer("/config/capabilityConfig"))?;
        let stream = match input.pointer("/textOptions/stream") {
            None | Some(Value::Null) => true,
            Some(value) => value.as_bool().ok_or("流式输出选项无效")?,
        } && streaming;
        let (url, body) = payload::build(protocol, base_url, model, prompt, input, stream)?;
        let address = url::Url::parse(&url).map_err(|_| "模型接口地址无效")?;
        if !address.username().is_empty()
            || address.password().is_some()
            || address.fragment().is_some()
            || address
                .query()
                .is_some_and(|q| protocol != Protocol::Gemini || !stream || q != "alt=sse")
            || !matches!(address.scheme(), "http" | "https")
            || address.host_str().is_none()
        {
            return Err("模型接口地址无效");
        }
        let body = serde_json::to_vec(&body).map_err(|_| "文本请求参数格式无效")?;
        Ok(Self {
            protocol,
            url,
            headers,
            body,
            pinned,
            stream,
        })
    }

    pub async fn send<F, Fut>(
        self,
        client: &SafeHttpClient,
        on_delta: F,
    ) -> Result<TextResult, ProviderClientError>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<(), ProviderClientError>>,
    {
        self.send_request(client, on_delta, false).await
    }

    pub(crate) async fn send_assistant<F, Fut>(
        self,
        client: &SafeHttpClient,
        on_delta: F,
    ) -> Result<TextResult, ProviderClientError>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<(), ProviderClientError>>,
    {
        if self.body.len() > 64 << 20 {
            return Err(ProviderClientError::PayloadTooLarge);
        }
        self.send_request(client, on_delta, true).await
    }

    async fn send_request<F, Fut>(
        self,
        client: &SafeHttpClient,
        on_delta: F,
        assistant: bool,
    ) -> Result<TextResult, ProviderClientError>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<(), ProviderClientError>>,
    {
        let pinned;
        let sender = if self.pinned {
            pinned = client.for_origin(&self.url)?;
            &pinned
        } else {
            client
        };
        crate::evidence::parsed(crate::evidence::Kind::Create, async {
            let res = sender
                .send_json(Method::POST, &self.url, self.headers, Some(self.body))
                .await?;
            if !res.status().is_success() {
                return Err(ProviderClientError::UpstreamStatus {
                    status: res.status().as_u16(),
                    message: "文本请求失败".into(),
                });
            }
            response::read(self.protocol, res, on_delta, assistant).await
        })
        .await
    }
}
