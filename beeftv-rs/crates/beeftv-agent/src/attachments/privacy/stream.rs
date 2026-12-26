use super::*;
use beeftv_providers::client::{
    ChatCompletionResponse, ProviderClientError as Error, stream_assistant_protocol,
};

fn private() -> Error {
    Error::Parse("助手内容含受保护的信息，已停止传输".into())
}

fn inline(part: &Value) -> bool {
    let Some(kind) = part["type"].as_str() else {
        return false;
    };
    let payload = &part[kind];
    let data = match kind {
        "image_url" | "video_url" if payload.as_object().is_some_and(|v| v.len() == 1) => {
            let Some((mime, bytes)) = payload["url"]
                .as_str()
                .and_then(|s| s.split_once(";base64,"))
            else {
                return false;
            };
            if !matches!(
                (kind, mime),
                (
                    "image_url",
                    "data:image/png" | "data:image/jpeg" | "data:image/webp"
                ) | ("video_url", "data:video/mp4")
            ) {
                return false;
            }
            bytes
        }
        "input_audio"
            if payload.as_object().is_some_and(|v| v.len() == 2) && payload["format"] == "wav" =>
        {
            payload["data"].as_str().unwrap_or_default()
        }
        _ => return false,
    };
    part.as_object().is_some_and(|v| v.len() == 2)
        && !data.is_empty()
        && data.len() <= (8 * 1024 * 1024usize).div_ceil(3) * 4
        && data.len().is_multiple_of(4)
        && data
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
}

impl Policy {
    fn verify(&self, messages: &[Value]) -> std::result::Result<(), Error> {
        for message in messages {
            let fields = message.as_object().ok_or_else(private)?;
            for (key, value) in fields {
                if key == "content"
                    && message["role"] == "user"
                    && let Some(parts) = value.as_array()
                {
                    for part in parts {
                        if part["type"] == "text" {
                            if part.as_object().is_none_or(|obj| obj.len() != 2) {
                                return Err(private());
                            }
                            self.checked(part["text"].as_str().ok_or_else(private)?)
                                .map_err(|_| private())?;
                        } else if !inline(part) {
                            return Err(private());
                        }
                    }
                } else if secret_field(key) || self.cleaned(value) != *value {
                    return Err(private());
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn stream<F, Fut>(
        &self,
        client: &SafeHttpClient,
        base_url: &str,
        api_key: &str,
        model: &str,
        messages: &[Value],
        tools: &[Value],
        on_delta: F,
    ) -> std::result::Result<ChatCompletionResponse, Error>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = std::result::Result<(), Error>>,
    {
        self.stream_protocol(
            "chat-completion",
            client,
            base_url,
            api_key,
            model,
            messages,
            tools,
            on_delta,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn stream_protocol<F, Fut>(
        &self,
        protocol: &str,
        client: &SafeHttpClient,
        base_url: &str,
        api_key: &str,
        model: &str,
        messages: &[Value],
        tools: &[Value],
        mut on_delta: F,
    ) -> std::result::Result<ChatCompletionResponse, Error>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = std::result::Result<(), Error>>,
    {
        self.verify(messages)?;
        let mut gate = Gate::new(self);
        let mut response = stream_assistant_protocol(
            protocol,
            client,
            base_url,
            api_key,
            model,
            messages,
            tools,
            |delta| {
                let ready = gate
                    .take(&delta, false)
                    .map(|v| (!v.is_empty()).then(|| on_delta(v)));
                async move {
                    match ready? {
                        Some(next) => next.await,
                        None => Ok(()),
                    }
                }
            },
        )
        .await?;
        for call in &response.tool_calls {
            if self.checked(&call.id).is_err()
                || self.checked(&call.name).is_err()
                || self.cleaned(&call.arguments) != call.arguments
            {
                return Err(private());
            }
        }
        let last = gate.take("", true)?;
        self.checked(&gate.sent).map_err(|_| private())?;
        if !last.is_empty() {
            on_delta(last).await?
        }
        response.content = gate.sent;
        Ok(response)
    }
}

// 分片尚未组成完整语句时不外发地址、编码正文或令牌。已发送部分与最终回执使用同一份处理结果。
struct Gate<'a> {
    policy: &'a Policy,
    pending: String,
    sent: String,
}
impl<'a> Gate<'a> {
    fn new(policy: &'a Policy) -> Self {
        Self {
            policy,
            pending: String::new(),
            sent: String::new(),
        }
    }

    fn take(&mut self, delta: &str, flush: bool) -> std::result::Result<String, Error> {
        let old = self.pending.len();
        self.pending.push_str(delta);
        let cut = if flush {
            self.pending.len()
        } else {
            let Some((pos, c)) = delta.char_indices().rfind(|(_, c)| {
                !c.is_ascii() || *c == '\n' || (self.pending.len() > 512 && c.is_whitespace())
            }) else {
                return Ok(String::new());
            };
            old + pos + c.len_utf8()
        };
        if !flush {
            // 机密本身可能包含空白或非英文字符。遇到尚未完整的前缀继续等待。
            let candidate = &self.pending[..cut];
            for key in self.policy.values.iter() {
                let from = candidate.len().saturating_sub(key.len().saturating_sub(1));
                if candidate
                    .char_indices()
                    .rev()
                    .take_while(|(i, _)| *i >= from)
                    .any(|(i, _)| key.starts_with(&candidate[i..]))
                {
                    return Ok(String::new());
                }
            }
        }
        let mut visible = std::mem::take(&mut self.pending);
        self.pending = visible.split_off(cut);
        for key in self.policy.values.iter() {
            if matches_value(&visible, key) {
                visible = visible.replace(key, HIDDEN)
            }
        }
        self.policy.checked(&visible).map_err(|_| private())?;
        self.sent.push_str(&visible);
        Ok(visible)
    }
}
