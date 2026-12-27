use super::{Kind, contract::*};
use beeftv_core::{AppError, Result};
use serde_json::{Value, json};
use std::collections::HashSet;

fn invalid() -> AppError {
    AppError::bad_request("请检查积分定价的模型、参数和价格")
}
fn field(v: &Value, k: &str, min: i64, max: i64) -> Result<i64> {
    v[k].as_i64()
        .filter(|x| (min..=max).contains(x))
        .ok_or_else(invalid)
}
fn text<'a>(v: &'a Value, k: &str, limit: usize) -> Result<&'a str> {
    v[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control))
        .ok_or_else(invalid)
}
fn flag(v: &Value, k: &str) -> Result<bool> {
    v.get(k)
        .map_or(Ok(false), |v| v.as_bool().ok_or_else(invalid))
}
fn options<'a>(v: &'a Value, k: &str, n: usize) -> Result<&'a [Value]> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) if a.len() <= n => Ok(a),
        _ => Err(invalid()),
    }
}
fn prices(source: &Value, row: &mut Value, kind: Kind) -> Result<()> {
    for &(key, min, max) in kind.price_fields() {
        row[key] = json!(field(source, key, min, max)?);
    }
    Ok(())
}
fn unique(seen: &mut HashSet<Value>, key: Value) -> Result<()> {
    if seen.insert(key) {
        Ok(())
    } else {
        Err(AppError::bad_request("相同模型和参数的费率不能重复"))
    }
}

pub(super) fn resolution(s: &str) -> String {
    let mut s = s.trim().to_ascii_lowercase();
    if (3..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        s.push('p');
    }
    s
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= MAX_TAG_CHARS
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}
pub(super) fn video_frames(roles: &str, op: &str, n: i64) -> bool {
    if roles.is_empty() {
        return matches!(op, "" | "reference_to_video");
    }
    FRAME_ROLES.contains(&roles)
        && matches!(op, "image_to_video" | "reference_to_video")
        && n >= roles.split(',').count() as i64
}
pub(super) fn audio_value(raw: &str, key: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() > 24 {
        return None;
    }
    let negative = s.starts_with('-');
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    let (whole, decimal) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty()
        || unsigned.ends_with('.')
        || !whole
            .bytes()
            .chain(decimal.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let decimal = decimal.trim_end_matches('0');
    if whole.is_empty() && decimal.is_empty() {
        return (key != "audioSpeed").then(|| "0".to_owned());
    }
    if negative && key != "audioPitch" {
        return None;
    }
    let mut out = if negative {
        "-".to_owned()
    } else {
        String::new()
    };
    out.push_str(if whole.is_empty() { "0" } else { whole });
    if !decimal.is_empty() {
        out.push('.');
        out.push_str(decimal);
    }
    Some(out)
}

fn image(v: &Value, row: &mut Value) -> Result<Value> {
    let size = text(v, "size", 11)?.to_ascii_lowercase();
    let quality = text(v, "quality", 160)?.to_ascii_lowercase();
    let (x, y) = size.split_once('x').ok_or_else(invalid)?;
    if ![x, y]
        .iter()
        .all(|s| (2..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
        || !token(&quality)
        || quality == "auto"
    {
        return Err(invalid());
    }
    row["size"] = json!(size);
    row["quality"] = json!(quality);
    row["allowReferenceImage"] = json!(flag(v, "allowReferenceImage")?);
    prices(v, row, Kind::Image)?;
    for (key, limit, advanced) in [
        ("referenceRates", IMAGE_REFERENCE_LIMIT, false),
        ("advancedRates", IMAGE_ADVANCED_LIMIT, true),
    ] {
        let mut tiers = Vec::new();
        let mut seen = HashSet::new();
        for input in options(v, key, limit)? {
            let n = field(
                input,
                "referenceImages",
                if advanced { 0 } else { 2 },
                MAX_IMAGE_REFERENCES,
            )?;
            let mut tier = json!({"referenceImages":n});
            if advanced {
                let mask = flag(input, "hasMask")?;
                let alpha = flag(input, "transparentBackground")?;
                if (!mask && !alpha) || (mask && n == 0) {
                    return Err(invalid());
                }
                tier["hasMask"] = json!(mask);
                tier["transparentBackground"] = json!(alpha);
            }
            unique(&mut seen, tier.clone())?;
            prices(input, &mut tier, Kind::Image)?;
            tiers.push(tier);
        }
        if !tiers.is_empty() {
            row[key] = json!(tiers);
        }
    }
    Ok(json!([size, quality]))
}

fn video(v: &Value, row: &mut Value) -> Result<Value> {
    let res = resolution(text(v, "resolution", 160)?);
    if !token(&res) {
        return Err(invalid());
    }
    row["resolution"] = json!(res);
    prices(v, row, Kind::Video)?;
    for k in VIDEO_OPTIONS {
        row[k] = json!(flag(v, k)?);
    }
    let mut tiers = Vec::new();
    let mut seen = HashSet::new();
    for input in options(v, "referenceRates", VIDEO_REFERENCE_LIMIT)? {
        let i = field(input, "referenceImages", 0, MAX_VIDEO_REFERENCES)?;
        let v = field(input, "referenceVideos", 0, MAX_VIDEO_REFERENCES)?;
        let a = field(input, "referenceAudios", 0, MAX_VIDEO_REFERENCES)?;
        let roles = input["frameRoles"].as_str().unwrap_or("");
        let op = input["operation"].as_str().unwrap_or("");
        if !(1..=MAX_VIDEO_REFERENCES).contains(&(i + v + a)) || !video_frames(roles, op, i) {
            return Err(invalid());
        }
        let mut tier = json!({"referenceImages":i,"referenceVideos":v,"referenceAudios":a,
            "frameRoles":roles,"operation":op,"generateAudio":flag(input,"generateAudio")?});
        unique(&mut seen, tier.clone())?;
        prices(input, &mut tier, Kind::Video)?;
        tiers.push(tier);
    }
    if !tiers.is_empty() {
        row["referenceRates"] = json!(tiers)
    }
    Ok(json!(res))
}

fn audio(v: &Value, row: &mut Value) -> Result<Value> {
    let voice = text(v, "voice", 120)?;
    let format = text(v, "format", 8)?.to_ascii_lowercase();
    if !AUDIO_FORMATS.contains(&format.as_str()) {
        return Err(invalid());
    }
    row["voice"] = json!(voice);
    row["format"] = json!(format);
    prices(v, row, Kind::Audio)?;
    let mut tiers = Vec::new();
    let mut seen = HashSet::new();
    for input in options(v, "advancedRates", AUDIO_ADVANCED_LIMIT)? {
        let n = field(input, "referenceAudios", 0, MAX_AUDIO_REFERENCES)?;
        let mut tier = json!({"referenceAudios":n});
        for key in AUDIO_OPTIONS {
            tier[key] = json!(audio_value(text(input, key, 24)?, key).ok_or_else(invalid)?);
        }
        if n == 0
            && tier["audioSpeed"] == "1"
            && tier["audioPitch"] == "0"
            && tier["audioVolume"] == "1"
        {
            return Err(invalid());
        }
        unique(&mut seen, tier.clone())?;
        let same = input["samePrice"].as_bool().ok_or_else(invalid)?;
        tier["samePrice"] = json!(same);
        if !same {
            prices(input, &mut tier, Kind::Audio)?;
        }
        tiers.push(tier);
    }
    if !tiers.is_empty() {
        row["advancedRates"] = json!(tiers);
    }
    Ok(json!([voice, format]))
}

fn modes() -> &'static [Value] {
    static ROWS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../../backend/internal/topaz/modes.json"
        ))
        .expect("invalid bundled upscale modes")
    });
    &ROWS
}

pub fn upscale_model_id(name: &str) -> Option<&'static str> {
    modes().iter().find(|v| {
        v["models"]
            .as_array()
            .is_some_and(|a| a.iter().any(|m| m == name))
    })?["modelId"]
        .as_str()
}

pub fn upscale_modes() -> &'static [Value] {
    static MODES: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
        let mut rows = modes().to_vec();
        for row in &mut rows {
            if let Some(fields) = row.as_object_mut() {
                fields.remove("modelId");
            }
        }
        rows
    });
    &MODES
}

fn upscale(v: &Value, row: &mut Value) -> Result<Value> {
    let media = text(v, "mediaType", 10)?;
    let mode = text(v, "mode", 30)?;
    let fmt = text(v, "outputFormat", 12)?.to_ascii_lowercase();
    let model = text(v, "model", MAX_MODEL_BYTES)?;
    let scale = field(v, "scale", 1, 4)?;
    if !upscale_modes().iter().any(|m| {
        m["mediaType"] == media
            && m["mode"] == mode
            && m["models"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == model))
            && m["scales"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == scale))
            && m["outputFormats"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == &fmt))
    }) {
        return Err(invalid());
    }
    *row = json!({"mediaType":media,"mode":mode,"model":model,
       "outputFormat":fmt,"scale":scale,"maxSourcePixels":field(v,"maxSourcePixels",1,MAX_PIXELS)?});
    let key = row.clone();
    prices(v, row, Kind::Upscale)?;
    Ok(key)
}

pub(super) fn rates(kind: Kind, data: &Value) -> Result<(i64, Vec<Value>)> {
    let revision = field(data, "revision", 0, MAX_REVISION)?;
    let inputs = data["items"]
        .as_array()
        .filter(|a| a.len() <= MAX_ITEMS)
        .ok_or_else(invalid)?;
    let mut rows = Vec::with_capacity(inputs.len());
    let mut seen = HashSet::new();
    for v in inputs {
        let mut row = json!({});
        if !matches!(kind, Kind::Transcription | Kind::Upscale) {
            let key = text(v, "modelKey", MAX_MODEL_BYTES)?;
            if !key
                .split_once("::")
                .is_some_and(|(a, b)| !a.trim().is_empty() && !b.trim().is_empty())
            {
                return Err(invalid());
            }
            row["modelKey"] = json!(key);
        }
        let params = match kind {
            Kind::Image => image(v, &mut row)?,
            Kind::Video => video(v, &mut row)?,
            Kind::Audio => audio(v, &mut row)?,
            Kind::Text | Kind::Art => {
                row["maxOutputTokens"] = json!(field(v, "maxOutputTokens", 1, MAX_TOKENS)?);
                prices(v, &mut row, kind)?;
                if kind == Kind::Art {
                    let stage = text(v, "stage", 60)?;
                    if !ART_STAGES.contains(&stage) {
                        return Err(invalid());
                    }
                    row["stage"] = json!(stage);
                    for (name, max) in ART_LIMITS {
                        row[name] = json!(field(v, name, 1, max)?);
                    }
                    json!(stage)
                } else {
                    Value::Null
                }
            }
            Kind::Upscale => upscale(v, &mut row)?,
            Kind::Transcription => {
                let model = text(v, "modelId", MAX_MODEL_BYTES)?;
                row["modelId"] = json!(model);
                prices(v, &mut row, kind)?;
                json!(model)
            }
        };
        unique(&mut seen, json!([row.get("modelKey"), params]))?;
        rows.push(row);
    }
    Ok((revision, rows))
}
