//! 仅投影内容参数，客户端的供应商字段、网络设置及工具参数不进入统一请求。
use super::*;
use references::Reference;
mod image;

pub(super) fn flag(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}
pub(super) fn number(v: &Value) -> Run<Option<f64>> {
    if v.is_null() || v == "" {
        return Ok(None);
    }
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
        .map(Some)
        .ok_or_else(before)
}
fn contains(list: &Value, key: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|v| v == key))
}

fn audio(input: &Value, model: &Value, refs: &[Reference<'_>]) -> Run<(String, Value)> {
    let cfg = &input["config"];
    let meta = &input["metadata"];
    let cap = &model["media_capabilities"]["audio"];
    let keys = &cap["options"];
    let operations = cap["operations"].as_array().ok_or_else(before)?;
    let mut operation = field(meta, "audioOperation");
    if operation.is_empty() && operations.len() == 1 {
        operation = operations[0].as_str().ok_or_else(before)?;
    }
    if field(model, "media_capabilities_version").is_empty()
        || cap["max_outputs"] != 1
        || !contains(&cap["operations"], operation)
        || !matches!(field(cfg, "audioFormat"), "" | "mp3")
        || refs
            .iter()
            .any(|r| !contains(&cap["reference_kinds"], r.kind))
        || refs.windows(2).any(|pair| pair[0].kind != pair[1].kind)
    {
        return Err(before());
    }
    let mut out = json!({});
    match operation {
        "synthesize" => {
            let voice = field(cfg, "audioVoice").trim();
            if !voice.is_empty() && !voice.eq_ignore_ascii_case("auto") {
                out["voice"] = json!(voice);
            } else if (!cap["controls"]["voice"].is_object()
                || cap["controls"]["voice"]["required"] == true)
                && refs.is_empty()
                && !contains(keys, "instructions")
            {
                return Err(TaskRunError::failed(
                    "REQUEST_NOT_SENT",
                    "请选择当前模型支持的声音",
                ));
            }
            let text = field(cfg, "audioInstructions").trim();
            if !text.is_empty() {
                out["instructions"] = json!(text);
            }
            for (key, name, default) in [
                ("audioSpeed", "speed", 1.0),
                ("audioPitch", "pitch", 0.0),
                ("audioVolume", "volume", 1.0),
            ] {
                let allowed = contains(keys, name);
                if (allowed || name == "speed")
                    && let Some(v) = number(&cfg[key])?
                    && (v != default || name == "speed" && allowed)
                {
                    out[name] = json!(v);
                }
            }
        }
        "generate" => {
            for (key, name) in [
                ("audioLyrics", "lyrics"),
                ("audioIsInstrumental", "is_instrumental"),
                ("audioLyricsOptimizer", "lyrics_optimizer"),
            ] {
                if let Some(v) = meta.get(key) {
                    if (name == "lyrics" && !v.is_string()) || (name != "lyrics" && !v.is_boolean())
                    {
                        return Err(before());
                    }
                    out[name] = v.clone();
                }
            }
        }
        _ => return Err(before()),
    }
    if out.as_object().unwrap().keys().any(|k| !contains(keys, k)) {
        return Err(before());
    }
    Ok((operation.into(), out))
}

fn resolution(raw: &str, cap: &Value) -> Option<String> {
    let value = raw.trim().to_ascii_lowercase();
    let normalized = match value.as_str() {
        "" | "auto" | "default" | "medium" | "high" => return None,
        "low" => "480p".into(),
        "4k" => "2160p".into(),
        "2k" => "1440p".into(),
        name if name.ends_with('p') => name.to_owned(),
        name => format!("{name}p"),
    };
    if !cap.is_object() {
        return Some(normalized);
    }
    let alt = match normalized.as_str() {
        "2160p" => "4k",
        "1440p" => "2k",
        _ => normalized.as_str(),
    };
    cap["resolutions"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|v| {
            [value.as_str(), normalized.as_str(), alt]
                .iter()
                .any(|s| s.eq_ignore_ascii_case(v))
        })
        .map(str::to_owned)
}

fn video(input: &Value, cap: &Value, refs: &[Reference<'_>]) -> Run<(String, Value)> {
    let cfg = &input["config"];
    let meta = &input["metadata"];
    let allowed = |name: &str| !cap.is_object() || cap[name]["supported"] == true;
    let mut out = json!({});
    if let Some(quality) = resolution(field(cfg, "vquality"), cap) {
        out["resolution"] = json!(quality);
    }
    if allowed("watermark")
        && let Some(v) = flag(&cfg["videoWatermark"])
    {
        out["watermark"] = json!(v);
    }
    if allowed("returnLastFrame")
        && (flag(&cfg["videoReturnLastFrame"]) == Some(true)
            || flag(&meta["returnLastFrame"]) == Some(true))
    {
        out["return_last_frame"] = json!(true);
    }
    let draft = field(meta, "videoDraftTaskId").trim();
    if !draft.is_empty() {
        if !valid_id(draft) {
            return Err(before());
        }
        out["draft_task_id"] = json!(draft);
        return Ok(("draft_to_final".into(), out));
    }
    if allowed("draft") && flag(&cfg["videoDraft"]) == Some(true) {
        out["draft"] = json!(true);
        out["resolution"] = json!("480p");
    }
    if cap["durationSupported"] != false
        && let Some(n) = number(&cfg["videoSeconds"])?
    {
        out["seconds"] = json!(n);
    }
    let aspect = field(cfg, "size").trim();
    if !aspect.is_empty()
        && (!cap.is_object() || cap["ratios"].as_array().is_some_and(|a| !a.is_empty()))
    {
        out["aspect_ratio"] = json!(aspect);
    }
    if allowed("generateAudio")
        && let Some(v) = flag(&cfg["videoGenerateAudio"])
    {
        out["generate_audio"] = json!(v);
    }
    for option in [
        "seed",
        "prompt_expansion_mode",
        "damage_level",
        "enable_safety_checker",
    ] {
        if let Some(v) = meta["videoH3Options"]
            .get(option)
            .filter(|v| v.is_string() || v.is_number() || v.is_boolean())
        {
            out[option] = v.clone();
        }
    }
    if let Some(time) = number(&meta["videoMiddleFrameTime"])? {
        out["middle_frame_time"] = json!(time);
    }
    let operation = match field(meta, "videoEditOperation").trim() {
        "" if refs.is_empty() => "text_to_video",
        "" if refs.iter().any(|r| r.role.ends_with("_frame")) => "image_to_video",
        "" => "reference_to_video",
        op if valid_id(op) => op,
        _ => return Err(before()),
    };
    Ok((operation.into(), out))
}

pub(super) fn build(
    c: &Client<'_>,
    t: &TaskRow,
    kind: &str,
    input: &Value,
    model: &Value,
    refs: &[Reference<'_>],
    wire: Transport,
) -> Run<Value> {
    let cfg = &input["config"];
    if wire == Transport::Speech {
        if !refs.is_empty() {
            return Err(before());
        }
        return legacy::speech_payload(t, input, &c.provider.model);
    }
    let bound = &cfg["managedReceipt"];
    let profile = |raw: &str, saved: &str| -> Run<&Value> {
        let announced = field(model, &format!("{raw}_version"));
        let current = field(bound, &format!("{saved}Version"));
        if !announced.is_empty() && !current.is_empty() && current != announced {
            return Err(before());
        }
        Ok(model
            .get(raw)
            .filter(|v| v.is_object())
            .unwrap_or(&bound[saved]))
    };
    let (operation, options) = match kind {
        "image" => (
            (if refs.is_empty() { "generate" } else { "edit" }).into(),
            image::build(
                cfg,
                profile("image_capabilities", "imageCapabilities")?,
                refs,
            ),
        ),
        "video" => video(
            input,
            profile("video_capabilities", "videoCapabilities")?,
            refs,
        )?,
        "audio" => {
            profile("media_capabilities", "mediaCapabilities")?;
            audio(input, model, refs)?
        }
        _ => return Err(before()),
    };
    let prefix = field(cfg, "systemPrompt").trim();
    let prompt = if operation == "draft_to_final" {
        String::new()
    } else if prefix.is_empty() {
        t.prompt.clone()
    } else {
        format!("{prefix}\n\n{}", t.prompt)
    };
    Ok(
        json!({"task_ref":t.id,"media_type":kind,"model":c.provider.model,"operation":operation,"input":{"prompt":prompt},"options":options}),
    )
}
