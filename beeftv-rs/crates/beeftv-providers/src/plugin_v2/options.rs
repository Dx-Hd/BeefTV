//! 网页配置与插件请求字段的统一映射。
use super::{parse_json_bool, parse_json_f64, parse_json_i64};
use serde_json::{Map, Value, json};

fn normalize_reference_media_array(items: &[Value]) -> Value {
    let mut normalized = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            Value::Object(map) => {
                let mut obj = map.clone();
                let resolved_val = ["value", "url", "dataUrl"].iter().find_map(|k| {
                    obj.get(*k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                });
                if let Some(ref val) = resolved_val {
                    if obj
                        .get("value")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        obj.insert("value".to_string(), json!(val));
                    }
                    if obj
                        .get("url")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        obj.insert("url".to_string(), json!(val));
                    }
                }
                if obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                    && let Some(mime) = obj
                        .get("mime_type")
                        .or_else(|| obj.get("type"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                {
                    obj.insert("mimeType".to_string(), json!(mime));
                }
                if obj
                    .get("filename")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                    && let Some(fname) = obj
                        .get("fileName")
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                {
                    obj.insert("filename".to_string(), json!(fname));
                }
                if obj
                    .get("role")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    obj.insert("role".to_string(), json!("reference"));
                }
                obj.entry("order".to_string()).or_insert_with(|| json!(idx));
                normalized.push(Value::Object(obj));
            }
            Value::String(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    normalized.push(json!({
                        "value": trimmed,
                        "url": trimmed,
                        "role": "reference",
                        "order": idx,
                    }));
                }
            }
            _ => {}
        }
    }
    Value::Array(normalized)
}

/// 画布配置和声明式协议使用不同字段层级。只投影标量选项，不将渠道配置复制到插件参数。
pub(crate) fn project_media_options(request: &mut Map<String, Value>) {
    let Some(config) = request.get("config").and_then(Value::as_object) else {
        return;
    };
    let scalar = |key: &str| match config.get(key)? {
        Value::String(v) if !v.trim().is_empty() => Some(json!(v.trim())),
        Value::Bool(v) => Some(json!(v.to_string())),
        Value::Number(v) => Some(json!(v.to_string())),
        _ => None,
    };
    let extra = [
        "audioVoice",
        "audioFormat",
        "audioSpeed",
        "audioInstructions",
        "transparentBackground",
        "count",
    ]
    .into_iter()
    .filter_map(|key| Some((key, scalar(key)?)))
    .collect::<Vec<_>>();
    let options = [
        ("mode", "seedreamMode"),
        ("format", "seedreamOutputFormat"),
        ("watermark", "seedreamWatermark"),
        ("optimize", "seedreamOptimize"),
        ("maxImages", "seedreamMaxImages"),
        ("transparent", "transparentBackground"),
    ]
    .into_iter()
    .filter_map(|(key, field)| Some((key, scalar(field)?)))
    .collect::<Vec<_>>();
    if !extra.is_empty()
        && let Some(dst) = request
            .entry("extra")
            .or_insert_with(|| json!({}))
            .as_object_mut()
    {
        for (key, value) in extra {
            dst.entry(key).or_insert(value);
        }
    }
    if !options.is_empty()
        && let Some(output) = request
            .entry("output")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        && let Some(dst) = output
            .entry("options")
            .or_insert_with(|| json!({}))
            .as_object_mut()
    {
        for (key, value) in options {
            dst.entry(key).or_insert(value);
        }
    }
}

pub(super) fn project_frontend_config_into_request(
    request: &mut Map<String, Value>,
    input_obj: &Map<String, Value>,
) {
    project_media_options(request);
    if let Some(cfg) = input_obj.get("config").and_then(Value::as_object) {
        if !request.contains_key("duration")
            && let Some(secs) = cfg.get("videoSeconds").and_then(parse_json_i64)
        {
            request.insert("duration".to_string(), json!(secs));
        }
        if !request.contains_key("aspectRatio")
            && let Some(size) = cfg
                .get("size")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            request.insert("aspectRatio".to_string(), json!(size));
        }
        if !request.contains_key("resolution")
            && let Some(res) = cfg
                .get("vquality")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            request.insert("resolution".to_string(), json!(res));
        }
        if !request.contains_key("quality")
            && let Some(q) = cfg
                .get("quality")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            request.insert("quality".to_string(), json!(q));
        }
        if !request.contains_key("count")
            && let Some(cnt) = cfg.get("count").and_then(parse_json_i64)
        {
            request.insert("count".to_string(), json!(cnt));
            request.entry("n".to_string()).or_insert_with(|| json!(cnt));
        }
        let gen_audio = cfg.get("videoGenerateAudio").and_then(parse_json_bool);
        if !request.contains_key("generateAudio")
            && let Some(ga) = gen_audio
        {
            request.insert("generateAudio".to_string(), json!(ga));
        }
        let watermark = cfg.get("videoWatermark").and_then(parse_json_bool);
        if !request.contains_key("watermark")
            && let Some(wm) = watermark
        {
            request.insert("watermark".to_string(), json!(wm));
        }
        if !request.contains_key("voice")
            && let Some(v) = cfg
                .get("audioVoice")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            request.insert("voice".to_string(), json!(v));
        }
        if !request.contains_key("format")
            && let Some(f) = cfg
                .get("audioFormat")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            request.insert("format".to_string(), json!(f));
        }
        if !request.contains_key("speed")
            && let Some(sp) = cfg.get("audioSpeed").and_then(parse_json_f64)
        {
            request.insert("speed".to_string(), json!(sp));
        }
        let extra = request
            .entry("extra".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(extra_map) = extra.as_object_mut() {
            if !extra_map.contains_key("aspectRatio")
                && let Some(size) = cfg
                    .get("size")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                extra_map.insert("aspectRatio".to_string(), json!(size));
            }
            if !extra_map.contains_key("generateAudio")
                && let Some(ga) = gen_audio
            {
                extra_map.insert("generateAudio".to_string(), json!(ga));
            }
            if !extra_map.contains_key("watermark")
                && let Some(wm) = watermark
            {
                extra_map.insert("watermark".to_string(), json!(wm));
            }
        }
    }

    if !request.contains_key("providerOptions")
        && let Some(po) = input_obj
            .get("metadata")
            .and_then(|m| m.get("providerOptions"))
    {
        request.insert("providerOptions".to_string(), po.clone());
    }
    if !request.contains_key("images")
        && let Some(arr) = input_obj.get("referenceImages").and_then(Value::as_array)
    {
        request.insert("images".to_string(), normalize_reference_media_array(arr));
    }
    if !request.contains_key("videos")
        && let Some(arr) = input_obj.get("referenceVideos").and_then(Value::as_array)
    {
        request.insert("videos".to_string(), normalize_reference_media_array(arr));
    }
    if !request.contains_key("audios")
        && let Some(arr) = input_obj.get("referenceAudios").and_then(Value::as_array)
    {
        request.insert("audios".to_string(), normalize_reference_media_array(arr));
    }
}
