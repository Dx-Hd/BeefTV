use super::{Protocol, TextResult};
use crate::client::ProviderClientError as Error;
use reqwest::Response;
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future};

const LIMIT: usize = 16 * 1024 * 1024;

fn malformed() -> Error {
    Error::Parse("上游文本响应无效或未完成".into())
}
fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

#[derive(Default)]
struct Tool {
    id: String,
    name: String,
    args: String,
    item_id: String,
    empty_input: bool,
}

impl Tool {
    fn update(&mut self, id: &Value, name: &Value, args: &Value) {
        if !string(id).is_empty() {
            self.id = string(id).to_owned()
        }
        if !string(name).is_empty() {
            self.name = string(name).to_owned()
        }
        match args {
            Value::Object(_) => self.args = args.to_string(),
            Value::String(data) => self.args.push_str(data),
            _ => {}
        }
    }
    fn finish(self, index: usize, assistant: bool) -> Result<Value, Error> {
        if assistant
            && (self.id.trim().is_empty()
                || (self.args.is_empty() && !self.empty_input)
                || self.args.len() > (256 << 10))
        {
            return Err(malformed());
        }
        if self.name.trim().is_empty() {
            return Err(malformed());
        }
        let args = if self.args.is_empty() {
            "{}".into()
        } else {
            self.args
        };
        if !serde_json::from_str::<Value>(&args).is_ok_and(|v| v.is_object()) {
            return Err(malformed());
        }
        let id = if self.id.is_empty() {
            format!("call_{index}")
        } else {
            self.id
        };
        Ok(json!({"id":id,"type":"function","function":{"name":self.name,"arguments":args}}))
    }
}

#[derive(Default)]
struct Decoder {
    text: String,
    tools: BTreeMap<usize, Tool>,
    done: bool,
    assistant: bool,
}

impl Decoder {
    fn chat(&mut self, v: &Value) -> Result<(), Error> {
        let first = &v["choices"][0];
        match string(&first["finish_reason"]) {
            "content_filter" | "error" => return Err(malformed()),
            reason if !reason.is_empty() => self.done = true,
            _ => {}
        }
        let item = first.get("delta").unwrap_or(&first["message"]);
        self.text.push_str(string(&item["content"]));
        for part in items(&item["content"]) {
            if part["type"] == "text" || part["type"] == "output_text" {
                self.text.push_str(string(&part["text"]));
            }
        }
        for (i, call) in items(&item["tool_calls"]).iter().enumerate() {
            let f = &call["function"];
            let index = call["index"].as_u64().map(|n| n as usize).unwrap_or(i);
            self.tools
                .entry(index)
                .or_default()
                .update(&call["id"], &f["name"], &f["arguments"]);
        }
        Ok(())
    }

    fn response_output(&mut self, i: usize, item: &Value) -> Result<String, Error> {
        if self.assistant
            && matches!(
                string(&item["status"]),
                "failed" | "cancelled" | "incomplete"
            )
        {
            return Err(malformed());
        }
        if item["type"] == "function_call" {
            if self.assistant {
                let slot = self.tools.entry(i).or_default();
                for (field, raw) in [
                    (&mut slot.id, &item["call_id"]),
                    (&mut slot.name, &item["name"]),
                    (&mut slot.item_id, &item["id"]),
                ] {
                    if !raw.is_null() {
                        let value = raw.as_str().ok_or_else(malformed)?;
                        if !field.is_empty() && value != field.as_str() {
                            return Err(malformed());
                        }
                        *field = value.to_owned();
                    }
                }
                if !item["arguments"].is_null() {
                    let args = item["arguments"].as_str().ok_or_else(malformed)?;
                    if !args.is_empty() {
                        if !args.starts_with(&slot.args) {
                            return Err(malformed());
                        }
                        slot.args = args.to_owned();
                    }
                }
            } else {
                let mut tool = Tool::default();
                tool.update(&item["call_id"], &item["name"], &item["arguments"]);
                self.tools.insert(i, tool);
            }
        }
        if !item["type"].is_null() && item["type"] != "message" {
            return Ok(String::new());
        }
        Ok(items(&item["content"])
            .iter()
            .filter(|part| part["type"] == "output_text" || part["type"] == "text")
            .map(|part| string(&part["text"]))
            .collect())
    }

    fn responses(&mut self, v: &Value, kind: &str) -> Result<(), Error> {
        let index = v["output_index"].as_u64().unwrap_or(0) as usize;
        match kind {
            "response.output_text.delta" => self.text.push_str(string(&v["delta"])),
            "response.output_text.done" if self.text.is_empty() => {
                self.text.push_str(string(&v["text"]))
            }
            "response.output_item.added" | "response.output_item.done" => {
                self.response_output(index, &v["item"])?;
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let slot = self.tools.entry(index).or_default();
                if self.assistant
                    && !slot.item_id.is_empty()
                    && v.get("item_id").is_some_and(|id| id != &slot.item_id)
                {
                    return Err(malformed());
                }
                if kind.ends_with(".delta") {
                    slot.args.push_str(string(&v["delta"]));
                } else {
                    let args = string(&v["arguments"]);
                    if self.assistant && !args.starts_with(&slot.args) {
                        return Err(malformed());
                    }
                    slot.args = args.to_owned();
                }
            }
            "response.completed" | "" => {
                let response = v.get("response").unwrap_or(v);
                if !response["error"].is_null()
                    || (self.assistant && response.get("status").is_some_and(|v| v != "completed"))
                    || matches!(
                        string(&response["status"]),
                        "failed" | "incomplete" | "cancelled"
                    )
                {
                    return Err(malformed());
                }
                let mut visible = String::new();
                for (i, item) in items(&response["output"]).iter().enumerate() {
                    visible.push_str(&self.response_output(i, item)?);
                }
                if !string(&response["output_text"]).is_empty() {
                    visible = string(&response["output_text"]).to_owned()
                }
                // 结束包通常包含完整正文，不能把已经交付过的增量再追加一次。
                if !visible.is_empty() {
                    if !visible.starts_with(&self.text) {
                        return Err(malformed());
                    }
                    self.text = visible;
                }
                self.done = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn claude(&mut self, v: &Value, kind: &str) -> Result<(), Error> {
        let index = v["index"].as_u64().unwrap_or(0) as usize;
        match kind {
            "content_block_delta" => {
                let delta = &v["delta"];
                if delta["type"] == "text_delta" {
                    self.text.push_str(string(&delta["text"]))
                }
                if delta["type"] == "input_json_delta" {
                    if self.assistant
                        && (!self.tools.contains_key(&index) || !delta["partial_json"].is_string())
                    {
                        return Err(malformed());
                    }
                    self.tools
                        .entry(index)
                        .or_default()
                        .args
                        .push_str(string(&delta["partial_json"]));
                }
            }
            "message_stop" => self.done = true,
            "content_block_start" | "message" | "" => {
                let start = kind == "content_block_start";
                let blocks = if start {
                    std::slice::from_ref(&v["content_block"])
                } else {
                    items(&v["content"])
                };
                for (i, block) in blocks.iter().enumerate() {
                    if block["type"] == "text" {
                        self.text.push_str(string(&block["text"]))
                    }
                    if block["type"] == "tool_use" {
                        let input =
                            if start && block["input"].as_object().is_some_and(|v| v.is_empty()) {
                                &Value::Null
                            } else {
                                &block["input"]
                            };
                        if self.assistant && self.tools.contains_key(&(index + i)) {
                            return Err(malformed());
                        }
                        let slot = self.tools.entry(index + i).or_default();
                        slot.empty_input =
                            start && block["input"].as_object().is_some_and(|o| o.is_empty());
                        slot.update(&block["id"], &block["name"], input);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn gemini(&mut self, v: &Value) -> Result<(), Error> {
        let candidate = &v["candidates"][0];
        if !string(&v["promptFeedback"]["blockReason"]).is_empty() {
            return Err(malformed());
        }
        match string(&candidate["finishReason"]) {
            "" => {}
            "STOP" | "MAX_TOKENS" => self.done = true,
            _ => return Err(malformed()),
        }
        for part in items(&candidate["content"]["parts"]) {
            if part["thought"] == true {
                continue;
            }
            self.text.push_str(string(&part["text"]));
            if let Some(call) = part.get("functionCall") {
                self.tools.entry(self.tools.len()).or_default().update(
                    &call["id"],
                    &call["name"],
                    &call["args"],
                );
            }
        }
        Ok(())
    }

    fn consume(&mut self, p: Protocol, event: &str, data: &[u8]) -> Result<String, Error> {
        if data == b"[DONE]" {
            if self.assistant && !self.tools.is_empty() && !self.done {
                return Err(malformed());
            }
            self.done = true;
            return Ok(String::new());
        }
        if self.assistant && !crate::client::validate_json_keys(data) {
            return Err(malformed());
        }
        let v = serde_json::from_slice::<Value>(data).map_err(|_| malformed())?;
        crate::evidence::metadata(&v);
        let kind = v["type"].as_str().unwrap_or(event);
        if !v.is_object()
            || !v["error"].is_null()
            || v["success"] == false
            || v["code"].as_i64().is_some_and(|n| n != 0 && n != 200)
            || matches!(
                kind,
                "error" | "response.failed" | "response.incomplete" | "response.cancelled"
            )
        {
            return Err(malformed());
        }
        if self.assistant
            && p == Protocol::Claude
            && [&v["stop_reason"], &v["delta"]["stop_reason"]]
                .iter()
                .any(|reason| {
                    !reason.is_null()
                        && !matches!(
                            reason.as_str(),
                            Some("end_turn" | "stop_sequence" | "tool_use")
                        )
                })
        {
            return Err(malformed());
        }
        let before = self.text.len();
        match p {
            Protocol::Chat => self.chat(&v)?,
            Protocol::Responses => self.responses(&v, kind)?,
            Protocol::Claude => self.claude(&v, kind)?,
            Protocol::Gemini => self.gemini(&v)?,
        }
        if self.assistant && (self.tools.len() > 32 || self.text.len() > 2 << 20) {
            return Err(Error::PayloadTooLarge);
        }
        Ok(self.text[before..].to_owned())
    }

    fn finish(self) -> Result<TextResult, Error> {
        let tool_calls = self
            .tools
            .into_iter()
            .map(|(i, tool)| tool.finish(i, self.assistant))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TextResult {
            text: self.text,
            tool_calls,
        })
    }
}

#[derive(Default)]
struct Frame {
    event: String,
    data: String,
}

impl Frame {
    fn line(&mut self, line: &[u8], p: Protocol, decoder: &mut Decoder) -> Result<String, Error> {
        let line = std::str::from_utf8(line)
            .map_err(|_| malformed())?
            .trim_end_matches('\r');
        if let Some(name) = line.strip_prefix("event:") {
            self.event = name.trim().to_owned()
        }
        if let Some(data) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n')
            }
            self.data.push_str(data.trim());
        }
        if line.is_empty() {
            let frame = std::mem::take(self);
            if !frame.data.is_empty() {
                return decoder.consume(p, &frame.event, frame.data.as_bytes());
            }
        }
        Ok(String::new())
    }
}

pub(super) async fn read<F, Fut>(
    p: Protocol,
    mut res: Response,
    mut on_delta: F,
    assistant: bool,
) -> Result<TextResult, Error>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let mut decoder = Decoder {
        assistant,
        ..Default::default()
    };
    let mut sse = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("text/event-stream"));
    let mut pending = Vec::new();
    let mut frame = Frame::default();
    let mut total = 0;
    while let Some(chunk) = res.chunk().await? {
        total += chunk.len();
        if total > LIMIT {
            return Err(Error::PayloadTooLarge);
        }
        pending.extend_from_slice(&chunk);
        if !sse
            && (pending.starts_with(b"data:")
                || pending.starts_with(b"event:")
                || pending.starts_with(b":"))
        {
            sse = true
        }
        if !sse {
            continue;
        }
        let mut offset = 0;
        while let Some(n) = pending[offset..].iter().position(|b| *b == b'\n') {
            let delta = frame.line(&pending[offset..offset + n], p, &mut decoder)?;
            if !delta.is_empty() {
                on_delta(delta).await?;
            }
            if decoder.done {
                return decoder.finish();
            }
            offset += n + 1;
        }
        pending.drain(..offset);
    }
    if sse {
        for line in [pending.as_slice(), b""] {
            let delta = frame.line(line, p, &mut decoder)?;
            if !delta.is_empty() {
                on_delta(delta).await?
            }
        }
        if !decoder.done {
            return Err(malformed());
        }
    } else if !pending.is_empty() {
        let delta = decoder.consume(p, "", &pending)?;
        if !delta.is_empty() {
            on_delta(delta).await?
        }
    }
    decoder.finish()
}
