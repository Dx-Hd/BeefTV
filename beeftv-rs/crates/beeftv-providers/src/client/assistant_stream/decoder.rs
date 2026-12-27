use super::*;
use std::collections::{BTreeMap, HashSet};

fn parse(bytes: &[u8]) -> Result<Value, Error> {
    if !validate_json_keys(bytes) {
        return Err(malformed());
    }
    serde_json::from_slice(bytes).map_err(|_| malformed())
}

fn safe_arguments(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(s) => secret.is_empty() || !s.contains(secret),
        Value::Object(map) => map.iter().all(|(k, v)| {
            !matches!(k.as_str(), "__proto__" | "prototype" | "constructor")
                && !k.chars().any(char::is_control)
                && (secret.is_empty() || !k.contains(secret))
                && safe_arguments(v, secret)
        }),
        Value::Array(items) => items.iter().all(|v| safe_arguments(v, secret)),
        _ => true,
    }
}

#[derive(Default)]
pub(super) struct Call {
    id: String,
    name: String,
    args: String,
    complete_object: bool,
}

impl Call {
    pub(super) fn update(&mut self, part: &Value) -> Result<(), Error> {
        if part
            .get("type")
            .is_some_and(|v| !v.is_null() && v != "function")
        {
            return Err(malformed());
        }
        let function = part["function"].as_object().ok_or_else(malformed)?;
        for (name, field, max) in [
            (part.get("id"), &mut self.id, 192),
            (function.get("name"), &mut self.name, 128),
        ] {
            if let Some(raw) = name.filter(|v| !v.is_null()) {
                let value = raw.as_str().ok_or_else(malformed)?;
                if value.is_empty() {
                    continue;
                }
                if value.len() > max
                    || (!field.is_empty() && field.as_str() != value)
                    || value.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(malformed());
                }
                if field.is_empty() {
                    field.push_str(value)
                }
            }
        }
        if let Some(raw) = function.get("arguments").filter(|v| !v.is_null()) {
            if self.complete_object {
                return Err(malformed());
            }
            match raw {
                Value::Object(_) if self.args.is_empty() => {
                    self.args = raw.to_string();
                    self.complete_object = true;
                }
                Value::String(fragment) => self.args.push_str(fragment),
                _ => return Err(malformed()),
            }
            if self.args.len() > ARGUMENT_LIMIT {
                return Err(Error::PayloadTooLarge);
            }
        }
        Ok(())
    }

    pub(super) fn finish(self, tools: &[Value], secret: &str) -> Result<ChatToolCall, Error> {
        if self.id.is_empty()
            || self.name.is_empty()
            || !self
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
            || !self
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            || (!secret.is_empty() && self.id.contains(secret))
            || !tools
                .iter()
                .any(|tool| tool["type"] == "function" && tool["function"]["name"] == self.name)
        {
            return Err(malformed());
        }
        let arguments = parse(self.args.as_bytes())?;
        if !arguments.is_object() || !safe_arguments(&arguments, secret) {
            return Err(malformed());
        }
        Ok(ChatToolCall {
            id: self.id,
            name: self.name,
            arguments,
        })
    }
}

pub(super) struct Decoder<'a> {
    tools: &'a [Value],
    secret: &'a str,
    calls: BTreeMap<usize, Call>,
    text: String,
    pending: String,
    pub(super) done: bool,
}

impl<'a> Decoder<'a> {
    pub(super) fn new(tools: &'a [Value], secret: &'a str) -> Self {
        Self {
            tools,
            secret,
            calls: BTreeMap::new(),
            text: String::new(),
            pending: String::new(),
            done: false,
        }
    }

    // 不把上游回显的授权发给界面，即便密钥刚好被分成两个增量。
    pub(super) fn text(&mut self, next: &str, flush: bool) -> Result<String, Error> {
        if self.text.len() + self.pending.len() + next.len() > MESSAGE_LIMIT {
            return Err(Error::PayloadTooLarge);
        }
        let mut segment = std::mem::take(&mut self.pending);
        segment.push_str(next);
        if !self.secret.is_empty() {
            if segment.contains(self.secret) {
                segment = segment.replace(self.secret, "[已隐藏]");
            }
            if !flush {
                let from = segment.len().saturating_sub(self.secret.len() - 1);
                if let Some((offset, _)) = segment
                    .char_indices()
                    .skip_while(|(pos, _)| *pos < from)
                    .find(|(pos, _)| self.secret.starts_with(&segment[*pos..]))
                {
                    self.pending = segment.split_off(offset);
                }
            }
        }
        if self.text.len() + segment.len() > MESSAGE_LIMIT {
            return Err(Error::PayloadTooLarge);
        }
        self.text.push_str(&segment);
        Ok(segment)
    }

    pub(super) fn calls(&mut self, parts: &Value, incremental: bool) -> Result<(), Error> {
        if parts.is_null() {
            return Ok(());
        }
        let list = parts.as_array().ok_or_else(malformed)?;
        if list.len() > CALL_LIMIT {
            return Err(Error::PayloadTooLarge);
        }
        let mut seen = HashSet::new();
        for (position, part) in list.iter().enumerate() {
            let index = match part.get("index") {
                Some(i) => i
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .filter(|n| *n < CALL_LIMIT)
                    .ok_or_else(malformed)?,
                None if !incremental || (list.len() == 1 && self.calls.len() <= 1) => position,
                None => return Err(malformed()),
            };
            if !seen.insert(index) {
                return Err(malformed());
            }
            self.calls.entry(index).or_default().update(part)?;
        }
        Ok(())
    }

    pub(super) fn consume(&mut self, raw: &[u8], sse: bool) -> Result<String, Error> {
        if sse && raw.trim_ascii() == b"[DONE]" {
            self.done = true;
            return Ok(String::new());
        }
        let response = parse(raw)?;
        crate::evidence::metadata(&response);
        if !response["error"].is_null()
            || response["code"]
                .as_i64()
                .is_some_and(|c| !matches!(c, 0 | 200))
        {
            return Err(malformed());
        }
        let choices = response["choices"].as_array().ok_or_else(malformed)?;
        if sse && choices.is_empty() && response["usage"].is_object() {
            return Ok(String::new());
        }
        if choices.len() != 1 || choices[0].get("index").is_some_and(|i| i != 0) {
            return Err(malformed());
        }
        let choice = &choices[0];
        let reason = match &choice["finish_reason"] {
            Value::Null => "",
            Value::String(s) if matches!(s.as_str(), "" | "stop" | "tool_calls") => s.as_str(),
            _ => return Err(malformed()),
        };
        let incremental = sse && choice["delta"].is_object();
        let msg = if incremental {
            &choice["delta"]
        } else {
            &choice["message"]
        };
        if !msg.is_object()
            || msg
                .get("role")
                .is_some_and(|v| !v.is_null() && v != "assistant")
            || !msg["function_call"].is_null()
            || !msg["refusal"].is_null()
        {
            return Err(malformed());
        }
        self.calls(&msg["tool_calls"], incremental)?;
        if reason == "tool_calls" && self.calls.is_empty() {
            return Err(malformed());
        }
        self.done = !sse || !reason.is_empty();
        let mut out = String::new();
        match &msg["content"] {
            Value::String(text) => out = self.text(text, false)?,
            Value::Array(items) => {
                for item in items {
                    let text = item["text"].as_str().ok_or_else(malformed)?;
                    out.push_str(&self.text(text, false)?);
                }
            }
            Value::Null => {}
            _ => return Err(malformed()),
        }
        Ok(out)
    }

    pub(super) fn finish(mut self) -> Result<(ChatCompletionResponse, String), Error> {
        if !self.done {
            return Err(malformed());
        }
        let tail = self.text("", true)?;
        if self.text.trim().is_empty() && self.calls.is_empty() {
            return Err(malformed());
        }
        let mut calls = Vec::with_capacity(self.calls.len());
        let mut ids = HashSet::new();
        for (index, part) in self.calls {
            let call = part.finish(self.tools, self.secret)?;
            if index != calls.len() || !ids.insert(call.id.clone()) {
                return Err(malformed());
            }
            calls.push(call);
        }
        Ok((
            ChatCompletionResponse {
                content: self.text,
                tool_calls: calls,
            },
            tail,
        ))
    }
}
