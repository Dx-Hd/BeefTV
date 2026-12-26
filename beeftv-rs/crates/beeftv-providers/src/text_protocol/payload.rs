use super::Protocol::{self, Chat, Claude, Gemini, Responses};
use crate::channelurl;
use serde_json::{Value, json};
use std::collections::HashMap;

type InputResult<T> = Result<T, &'static str>;

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn media(p: Protocol, kind: &str, url: &str, mime: &str, name: &str) -> InputResult<Value> {
    if !(url.starts_with("https://") || url.starts_with("http://") || url.starts_with("data:")) {
        return Err("文本参考素材不可用，请重新选择素材");
    }
    let data = url
        .strip_prefix("data:")
        .and_then(|s| s.split_once(";base64,"));
    if url.starts_with("data:") && data.is_none() {
        return Err("参考素材数据格式无效");
    }
    let mime = if mime.is_empty() {
        match kind {
            "video" => "video/mp4",
            "image" => "image/png",
            _ => "application/octet-stream",
        }
    } else {
        mime
    };
    Ok(match p {
        Gemini => {
            if let Some((mime, bytes)) = data {
                json!({"inlineData":{"mimeType":mime,"data":bytes}})
            } else {
                json!({"fileData":{"fileUri":url,"mimeType":mime}})
            }
        }
        Claude => {
            if kind == "video" {
                return Err("当前文本协议不支持视频输入");
            }
            let source = if let Some((mime, bytes)) = data {
                json!({"type":"base64","media_type":mime,"data":bytes})
            } else {
                json!({"type":"url","url":url})
            };
            json!({"type":if kind=="image" {"image"} else {"document"},"source":source})
        }
        Chat | Responses if kind == "file" => {
            let mut file = json!({"filename":name});
            file[if data.is_some() {
                "file_data"
            } else {
                "file_url"
            }] = json!(url);
            if p == Chat {
                json!({"type":"file","file":file})
            } else {
                file["type"] = json!("input_file");
                file
            }
        }
        Responses if kind == "video" => json!({"type":"input_video","video_url":url}),
        Responses => json!({"type":"input_image","image_url":url}),
        Chat if kind == "video" => json!({"type":"video_url","video_url":{"url":url}}),
        Chat => json!({"type":"image_url","image_url":{"url":url}}),
    })
}

fn content(p: Protocol, value: &Value) -> InputResult<Value> {
    if let Some(text) = value.as_str() {
        return Ok(if p == Gemini {
            json!([{"text":text}])
        } else {
            value.clone()
        });
    }
    let mut out = Vec::new();
    for part in value.as_array().ok_or("文本消息格式无效")? {
        out.push(match string(&part["type"]) {
            "text" => match p {
                Gemini => json!({"text":part["text"]}),
                Responses => json!({"type":"input_text","text":part["text"]}),
                _ => json!({"type":"text","text":part["text"]}),
            },
            "input_audio" => {
                use base64::{Engine, engine::general_purpose::STANDARD};
                let audio = &part["input_audio"];
                let data = string(&audio["data"]);
                if audio["format"] != "wav" || data.len() > 4 * 1024 * 1024 {
                    return Err("音频数据格式无效");
                }
                let raw = STANDARD.decode(data).map_err(|_| "音频数据格式无效")?;
                if raw.len() < 44
                    || !raw.starts_with(b"RIFF")
                    || &raw[8..16] != b"WAVEfmt "
                    || raw[20..22] != [1, 0]
                    || &raw[36..40] != b"data"
                {
                    return Err("音频数据格式无效");
                }
                match p {
                    Chat => {
                        json!({"type":"input_audio","input_audio":{"format":"wav","data":data}})
                    }
                    Gemini => json!({"inlineData":{"mimeType":"audio/wav","data":data}}),
                    _ => return Err("当前文本协议不支持音频输入"),
                }
            }
            key @ ("image_url" | "video_url" | "file_url") => {
                let file = &part[key];
                media(
                    p,
                    key.trim_end_matches("_url"),
                    string(&file["url"]),
                    string(&file["mimeType"]),
                    string(&file["name"]),
                )?
            }
            _ => return Err("文本消息包含未知内容类型"),
        })
    }
    Ok(Value::Array(out))
}

fn messages(
    p: Protocol,
    prompt: &str,
    input: &Value,
    canonical: &Value,
) -> InputResult<(String, Vec<Value>)> {
    let mut system = [
        &canonical["systemPrompt"],
        &input["config"]["systemPrompt"],
        &input["systemPrompt"],
    ]
    .into_iter()
    .map(string)
    .map(str::trim)
    .find(|s| !s.is_empty())
    .unwrap_or_default()
    .to_owned();
    let mut out = Vec::new();
    let mut names = HashMap::new();
    let history = if canonical.is_object() {
        &canonical["messages"]
    } else if input["textHistory"].is_array() {
        &input["textHistory"]
    } else {
        &input["messages"]
    };
    for item in array(history) {
        if item["type"] == "function_call" && canonical.is_object() {
            let (id, name, args) = (
                string(&item["call_id"]),
                string(&item["name"]),
                string(&item["arguments"]),
            );
            names.insert(id, name);
            let arguments = serde_json::from_str::<Value>(args).map_err(|_| "历史工具参数无效")?;
            out.push(match p {
                Responses=>json!({"type":"function_call","call_id":id,"name":name,"arguments":args}),
                Chat=>json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args}}]}),
                Claude=>json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":name,"input":arguments}]}),
                Gemini=>json!({"role":"model","parts":[{"functionCall":{"id":id,"name":name,"args":arguments}}]}),
            });
            continue;
        }
        let role = string(&item["role"]).trim().to_ascii_lowercase();
        let data = &item["content"];
        if role == "tool" && canonical.is_object() {
            let id = string(&item["tool_call_id"]);
            let name = names.get(id).ok_or("找不到历史工具请求")?;
            out.push(match p {
                Responses=>json!({"type":"function_call_output","call_id":id,"output":data}),
                Chat=>json!({"role":"tool","tool_call_id":id,"content":data}),
                Claude=>json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":data}]}),
                Gemini=>json!({"role":"user","parts":[{"functionResponse":{"id":id,"name":name,"response":{"result":data}}}]}),
            });
            continue;
        }
        if role == "system" && !input["textHistory"].is_array() {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(string(data));
            continue;
        }
        if !matches!(role.as_str(), "user" | "assistant")
            || (!data.is_array() && string(data).trim().is_empty())
        {
            continue;
        }
        let value = content(p, data)?;
        out.push(if p == Gemini {
            json!({"role":if role=="assistant" {"model"}else{"user"},"parts":value})
        } else {
            json!({"role":role,"content":value})
        });
    }
    if !canonical.is_object()
        && (input["textHistory"].is_array() || !out.iter().any(|msg| msg["role"] == "user"))
    {
        let mut parts = vec![json!({"type":"text","text":prompt})];
        for (field, key) in [
            ("referenceImages", "image_url"),
            ("referenceVideos", "video_url"),
        ] {
            for file in array(&input[field]) {
                let url = [&file["url"], &file["value"], file]
                    .into_iter()
                    .map(string)
                    .find(|s| !s.is_empty())
                    .unwrap_or_default();
                parts.push(json!({"type":key,(key):{"url":url,"mimeType":file["mimeType"]}}));
            }
        }
        let data = if parts.len() == 1 && p != Responses {
            json!(prompt)
        } else {
            Value::Array(parts)
        };
        let value = content(p, &data)?;
        out.push(if p == Gemini {
            json!({"role":"user","parts":value})
        } else {
            json!({"role":"user","content":value})
        });
    }
    if out.is_empty() {
        return Err("缺少文本消息");
    }
    if !system.is_empty() && matches!(p, Chat | Responses) {
        out.insert(0, json!({"role":"system","content":system}));
    }
    if p == Claude && canonical.is_object() {
        // 同次助手回复中的文字与工具请求共用一条消息，所有工具回执紧跟在同一个用户消息中。
        let mut combined = Vec::<Value>::with_capacity(out.len());
        for mut next in out {
            if let Some(previous) = combined.last_mut()
                && previous["role"] == next["role"]
                && matches!(
                    next.pointer("/content/0/type").and_then(Value::as_str),
                    Some("tool_use" | "tool_result")
                )
            {
                if previous["content"].is_string() {
                    previous["content"] = json!([{"type":"text","text":previous["content"]}]);
                }
                previous["content"]
                    .as_array_mut()
                    .ok_or("历史消息格式无效")?
                    .append(
                        next["content"]
                            .as_array_mut()
                            .ok_or("历史工具消息格式无效")?,
                    );
            } else {
                combined.push(next)
            }
        }
        out = combined;
    }
    Ok((system, out))
}

fn tools(p: Protocol, body: &mut Value, canonical: &Value) -> InputResult<()> {
    let mut tools = Vec::new();
    for item in array(&canonical["tools"]) {
        let f = &item["function"];
        if item["type"] != "function"
            || string(&f["name"]).trim().is_empty()
            || !f["parameters"].is_object()
        {
            return Err("工具定义无效");
        }
        let mut definition = json!({"name":f["name"]});
        definition[if p == Claude {
            "input_schema"
        } else {
            "parameters"
        }] = f["parameters"].clone();
        if f["description"].is_string() {
            definition["description"] = f["description"].clone()
        }
        if matches!(p, Chat | Responses) && f["strict"].is_boolean() {
            definition["strict"] = f["strict"].clone()
        }
        tools.push(match p {
            Chat => json!({"type":"function","function":definition}),
            Responses => {
                definition["type"] = json!("function");
                definition
            }
            _ => definition,
        });
    }
    if tools.is_empty() {
        return Ok(());
    }
    body["tools"] = if p == Gemini {
        json!([{"functionDeclarations":tools}])
    } else {
        Value::Array(tools)
    };
    let choice = &canonical["toolChoice"];
    if choice.is_null() || choice == "auto" {
        return Ok(());
    }
    let named = choice["name"].as_str().filter(|name| !name.is_empty());
    if named.is_none() && choice != "required" {
        return Err("工具选择无效");
    }
    match p {
        Gemini => {
            let mut config = json!({"mode":"ANY"});
            if let Some(name) = named {
                config["allowedFunctionNames"] = json!([name])
            }
            body["toolConfig"] = json!({"functionCallingConfig":config});
        }
        Claude => {
            body["tool_choice"] = match named {
                Some(name) => json!({"type":"tool","name":name}),
                None => json!({"type":"any"}),
            }
        }
        Chat | Responses => {
            body["tool_choice"] = match named {
                Some(name) if p == Chat => json!({"type":"function","function":{"name":name}}),
                Some(name) => json!({"type":"function","name":name}),
                None => json!("required"),
            }
        }
    }
    Ok(())
}

pub(super) fn build(
    p: Protocol,
    base: &str,
    model: &str,
    prompt: &str,
    input: &Value,
    stream: bool,
) -> InputResult<(String, Value)> {
    let canonical = &input["agentRequests"]["canonical"];
    let prompt = input["prompt"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(prompt);
    let (system, msgs) = messages(p, prompt, input, canonical)?;
    let tokens = input["maxOutputTokens"].as_u64().filter(|n| *n > 0);
    let mut body = json!({"stream":stream,"model":model});
    let url = match p {
        Chat => {
            body["messages"] = Value::Array(msgs);
            channelurl::join(base, "/chat/completions", "/v1")
        }
        Responses => {
            body["input"] = if msgs.len() == 1
                && !canonical.is_object()
                && msgs[0]["content"]
                    .as_array()
                    .is_some_and(|parts| parts.len() == 1 && parts[0]["type"] == "input_text")
            {
                msgs[0]["content"][0]["text"].clone()
            } else {
                Value::Array(msgs)
            };
            channelurl::join(base, "/responses", "/v1")
        }
        Claude => {
            body["messages"] = Value::Array(msgs);
            body["max_tokens"] = json!(tokens.unwrap_or(4096));
            if !system.is_empty() {
                body["system"] = json!(system)
            }
            channelurl::join(base, "/messages", "/v1")
        }
        Gemini => {
            let name = model.strip_prefix("models/").unwrap_or(model);
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains(['/', '\\', '?', '#', ':', '%'])
                || name.chars().any(char::is_whitespace)
            {
                return Err("模型标识不能用于 Gemini 接口");
            }
            let action = if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            };
            body = json!({"contents":msgs});
            if !system.is_empty() {
                body["systemInstruction"] = json!({"parts":[{"text":system}]})
            }
            channelurl::join(base, &format!("/models/{name}:{action}"), "/v1beta")
        }
    };
    if let Some(tokens) = tokens {
        match p {
            Gemini => body["generationConfig"]["maxOutputTokens"] = json!(tokens),
            Responses => body["max_output_tokens"] = json!(tokens),
            _ => body["max_tokens"] = json!(tokens),
        }
    }
    if let Some(temp) = input["temperature"].as_f64() {
        if p == Gemini {
            body["generationConfig"]["temperature"] = json!(temp)
        } else {
            body["temperature"] = json!(temp)
        }
    }
    tools(p, &mut body, canonical)?;
    Ok((url, body))
}
