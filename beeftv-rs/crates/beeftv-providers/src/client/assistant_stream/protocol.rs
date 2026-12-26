//! 将 Durable 工具历史转换成文本协议的公共输入。一次模型请求只选择一个已声明的协议。
use super::*;
use crate::text_protocol::{Protocol, TextRequest};
use serde_json::json;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssistantInputError {
    UnsupportedProtocol,
    UnsupportedVideo,
    UnsupportedAudio,
}
impl AssistantInputError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::UnsupportedProtocol => "model_protocol_unsupported",
            Self::UnsupportedVideo => "assistant_video_unsupported",
            Self::UnsupportedAudio => "assistant_audio_unsupported",
        }
    }
    pub fn message(self) -> &'static str {
        match self {
            Self::UnsupportedProtocol => "该模型的协议不支持内置助手会话",
            Self::UnsupportedVideo => "当前助手模型协议不支持视频输入，请更换协议或移除视频",
            Self::UnsupportedAudio => "当前助手模型协议不支持音频输入，请更换协议或移除音频",
        }
    }
}

fn protocol(id: &str) -> Result<Protocol, AssistantInputError> {
    match id.trim() {
        "chat-completion" => Ok(Protocol::Chat),
        "claude-api" => Ok(Protocol::Claude),
        "responses" | "openai-response" => Ok(Protocol::Responses),
        _ => Err(AssistantInputError::UnsupportedProtocol),
    }
}

pub fn check_assistant_inputs(id: &str, messages: &[Value]) -> Result<(), AssistantInputError> {
    let p = protocol(id)?;
    for part in messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
    {
        match part["type"].as_str() {
            Some("video_url") if p == Protocol::Claude => {
                return Err(AssistantInputError::UnsupportedVideo);
            }
            Some("input_audio") if p != Protocol::Chat => {
                return Err(AssistantInputError::UnsupportedAudio);
            }
            _ => {}
        }
    }
    Ok(())
}

fn canonical(messages: &[Value], tools: &[Value]) -> Result<Value, Error> {
    let mut history = Vec::new();
    let mut pending = HashSet::new();
    let mut seen = HashSet::new();
    for item in messages {
        let role = item["role"].as_str().ok_or_else(malformed)?;
        if !pending.is_empty() && role != "tool" {
            return Err(malformed());
        }
        match role {
            "assistant" if item["tool_calls"].is_array() => {
                if item["content"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    history.push(json!({"role":"assistant","content":item["content"]}));
                }
                for call in item["tool_calls"].as_array().ok_or_else(malformed)? {
                    let mut verified = decoder::Call::default();
                    verified.update(call)?;
                    let parsed = verified.finish(tools, "")?;
                    if !seen.insert(parsed.id.clone()) {
                        return Err(malformed());
                    }
                    pending.insert(parsed.id.clone());
                    history.push(json!({"type":"function_call","call_id":parsed.id,"name":parsed.name,"arguments":parsed.arguments.to_string()}));
                }
            }
            "tool" => {
                let id = item["tool_call_id"].as_str().ok_or_else(malformed)?;
                if !pending.remove(id) || !item["content"].is_string() {
                    return Err(malformed());
                }
                history.push(item.clone());
            }
            "system" | "user" | "assistant" => history.push(item.clone()),
            _ => return Err(malformed()),
        }
    }
    if !pending.is_empty() {
        return Err(malformed());
    }
    let mut input = json!({"agentRequests":{"canonical":{"tools":tools,"toolChoice":"auto"}}});
    input["agentRequests"]["canonical"]["messages"] = Value::Array(history);
    Ok(input)
}

#[allow(clippy::too_many_arguments)]
pub async fn stream_assistant_protocol<F, Fut>(
    protocol_id: &str,
    client: &SafeHttpClient,
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: &[Value],
    tools: &[Value],
    mut on_delta: F,
) -> Result<ChatCompletionResponse, Error>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let unsupported = |e: AssistantInputError| Error::Parse(e.message().into());
    check_assistant_inputs(protocol_id, messages).map_err(unsupported)?;
    if protocol(protocol_id).map_err(unsupported)? == Protocol::Chat {
        return stream_assistant(client, base_url, api_key, model, messages, tools, on_delta).await;
    }
    if messages.len() > 512 || tools.len() > 256 || model.len() > 1024 {
        return Err(Error::PayloadTooLarge);
    }
    let request = TextRequest::prepare(
        protocol_id,
        base_url,
        model,
        api_key,
        &[],
        true,
        "",
        &canonical(messages, tools)?,
    )
    .map_err(|msg| Error::Parse(msg.into()))?;
    let mut decoder = decoder::Decoder::new(tools, api_key.trim());
    let result = request
        .send_assistant(client, |next| {
            let ready = decoder
                .text(&next, false)
                .map(|s| (!s.is_empty()).then(|| on_delta(s)));
            async move {
                match ready? {
                    Some(delta) => delta.await,
                    None => Ok(()),
                }
            }
        })
        .await
        .map_err(|e| match e {
            Error::Http(cause) => Error::Http(cause.without_url()),
            other => other,
        })?;
    decoder.calls(&Value::Array(result.tool_calls), false)?;
    decoder.done = true;
    let (reply, tail) = decoder.finish()?;
    if !tail.is_empty() {
        on_delta(tail).await?
    }
    Ok(reply)
}
