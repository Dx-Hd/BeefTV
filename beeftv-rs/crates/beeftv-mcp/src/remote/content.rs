use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_core::model_config::credential_key;

fn private(key: &str) -> bool {
    credential_key(key)
        || matches!(
            key.replace(['_', '-'], "").to_ascii_lowercase().as_str(),
            "env"
                | "environment"
                | "filepath"
                | "localpath"
                | "datadir"
                | "clienttoken"
                | "tokendigest"
                | "tokenhash"
                | "session"
                | "sessiontoken"
                | "ownertoken"
                | "desktoptoken"
                | "secret"
                | "credentials"
        )
}

pub(crate) fn redact(v: &mut Value, token: &str) {
    scrub(v, token, true)
}

fn scrub(v: &mut Value, token: &str, embedded: bool) {
    match v {
        Value::Object(map) => {
            map.retain(|k, _| !private(k) && (token.is_empty() || !k.contains(token)));
            for (name, data) in map {
                if matches!(name.as_str(), "baseUrl" | "referenceAssetOrigin")
                    && data.as_str().is_some_and(|v| v.contains(['?', '#', '@']))
                {
                    *data = Value::Null
                } else if embedded
                    && matches!(
                        name.as_str(),
                        "payloadJson" | "inputJson" | "resultJson" | "styleProfileJson"
                    )
                    && data.is_string()
                {
                    let mut nested =
                        serde_json::from_str(data.as_str().unwrap_or_default()).unwrap_or(Value::Null);
                    scrub(&mut nested, token, false);
                    *data = Value::String(nested.to_string());
                } else {
                    scrub(data, token, embedded);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|item| scrub(item, token, embedded)),
        Value::String(text) if !token.is_empty() && text.contains(token) => {
            *text = text.replace(token, "[redacted]")
        }
        _ => (),
    }
}

fn attach(part: &mut Value, blocks: &mut Vec<Value>) {
    let Some(data) = part.as_object_mut().and_then(|v| v.remove("data")) else {
        return;
    };
    let mime = part["mimeType"].as_str().unwrap_or_default();
    let kind = if mime.starts_with("image/") {
        "image"
    } else if mime.starts_with("audio/") {
        "audio"
    } else {
        part["note"] = json!("当前 MCP 媒体块支持图片和音频，其他内容请按资源标识读取");
        return;
    };
    let Some(bytes) = data
        .as_str()
        .and_then(|s| STANDARD.decode(s).ok())
        .map(|v| v.len())
        .filter(|n| *n > 0)
    else {
        part["note"] = json!("媒体内容无法解码");
        return;
    };
    blocks.push(json!({"type":kind,"mimeType":mime,"data":data}));
    part["bytes"] = json!(bytes);
    part["attachedAs"] = json!(kind);
}

pub(super) fn mcp(mut data: Value) -> Value {
    let mut blocks = vec![Value::Null];
    if data["op"].as_str().is_some_and(|op| op.starts_with("media."))
        && data["result"]["content"].is_array()
    {
        for item in data["result"]["content"].as_array_mut().unwrap() {
            attach(item, &mut blocks);
        }
    } else if data["mimeType"]
        .as_str()
        .is_some_and(|mime| mime.starts_with("image/") || mime.starts_with("audio/"))
    {
        attach(&mut data, &mut blocks)
    }
    blocks[0] = json!({"type":"text","text":data.to_string()});
    json!({"content":blocks,"isError":false})
}
