use super::{Kind, normalize};
use beeftv_core::{AppError, Result};
use beeftv_db::Database;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Target {
    pub model_key: String,
    pub kind: String,
    pub parameters: BTreeMap<String, String>,
    pub text: String,
    pub reference_images: i64,
    pub reference_videos: i64,
    pub reference_audios: i64,
    pub has_mask: bool,
}
impl Target {
    pub(super) fn param(&self, key: &str) -> &str {
        self.parameters.get(key).map_or("", |v| v.trim())
    }
    fn only(&self, keys: &[&str]) -> bool {
        self.parameters
            .iter()
            .all(|(k, v)| v.trim().is_empty() || k == "count" || keys.contains(&k.as_str()))
    }
    fn boolean(&self, key: &str) -> Option<bool> {
        match self.param(key) {
            "" | "false" => Some(false),
            "true" => Some(true),
            _ => None,
        }
    }
    pub(super) fn validate(&self) -> Result<()> {
        if [
            self.reference_images,
            self.reference_videos,
            self.reference_audios,
        ]
        .iter()
        .any(|&i| i < 0 || i > i32::MAX as i64)
        {
            return Err(AppError::bad_request("参考素材数量无效"));
        }
        Ok(())
    }
}

fn entries<'a>(rate: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    rate[k].as_array().into_iter().flatten()
}

fn video(t: &Target, r: &Value) -> Option<(i64, String, Value)> {
    let res = normalize::resolution(t.param("vquality"));
    let aspect = t.param("size");
    let voice = t.boolean("generateAudio")?;
    let seconds = t.param("seconds").parse::<f64>().ok()?;
    let millis = (seconds * 1000.0).round();
    let (images, videos, audios) = (t.reference_images, t.reference_videos, t.reference_audios);
    let roles = t.param("videoFrameRoles");
    let operation = t.param("videoFrameOperation");
    if res != r["resolution"].as_str()?
        || !matches!(aspect, "16:9" | "9:16")
        || (aspect == "9:16" && r["allowPortrait"] != true)
        || !seconds.is_finite()
        || seconds > 3600.0
        || millis < 1.0
        || (seconds * 1000.0 - millis).abs() >= 0.000001
        || images + videos + audios > 50
        || !normalize::video_frames(roles, operation, images)
    {
        return None;
    }
    let tier = entries(r, "referenceRates").find(|s| {
        s["referenceImages"] == images
            && s["referenceVideos"] == videos
            && s["referenceAudios"] == audios
            && s["frameRoles"] == roles
            && s["operation"] == operation
            && s["generateAudio"] == voice
    });
    if tier.is_none()
        && ((voice && r["allowGenerateAudio"] != true)
            || (images > 0 && r["allowImageReferences"] != true)
            || (videos > 0 && r["allowVideoReferences"] != true)
            || (audios > 0 && r["allowAudioReferences"] != true))
    {
        return None;
    }
    let unit = tier.unwrap_or(r)["pointsPerSecond"].as_i64()?;
    let point = (unit * millis as i64 + 999) / 1000;
    Some((
        point,
        format!(
            "{res} · {aspect}，{seconds} 秒 × {unit} 积分/秒{}",
            if voice { "，生成声音" } else { "" }
        ),
        {
            let cost = tier.unwrap_or(r)["apiCostMicros"].as_i64()?;
            json!({"resolution":res,"aspectRatio":aspect,"durationMs":millis as i64,"pointsPerSecond":unit,
            "generateAudio":voice,"apiCostMicrosPerSec":cost,"apiCostMicros":(cost*(millis as i64)+999)/1000})
        },
    ))
}

fn image(t: &Target, r: &Value) -> Option<(i64, String, Value)> {
    let size = t.param("size").to_ascii_lowercase();
    let quality = t.param("quality").to_ascii_lowercase();
    let alpha = t.boolean("transparentBackground")?;
    let n = t.reference_images;
    if r["size"] != size
        || r["quality"] != quality
        || n > 16
        || t.reference_audios != 0
        || t.reference_videos != 0
        || !t.only(&["size", "quality", "transparentBackground"])
    {
        return None;
    }
    let selected = if alpha || t.has_mask {
        entries(r, "advancedRates").find(|v| {
            v["referenceImages"] == n
                && v["hasMask"] == t.has_mask
                && v["transparentBackground"] == alpha
        })?
    } else if n > 1 {
        entries(r, "referenceRates").find(|v| v["referenceImages"] == n)?
    } else if n == 1 && r["allowReferenceImage"] != true {
        return None;
    } else {
        r
    };
    let points = selected["pointsPerImage"].as_i64()?;
    Some((
        points,
        format!("{size} · {quality}，{points} 积分/张，{n} 张参考图"),
        json!({"size":size,"quality":quality,"hasMask":t.has_mask,"transparentBackground":alpha,
            "apiCostMicros":selected["apiCostMicros"]}),
    ))
}

fn audio(t: &Target, r: &Value) -> Option<(i64, String, Value)> {
    let voice = t.param("audioVoice");
    let chars = t.text.chars().count() as i64;
    if r["voice"] != voice
        || r["format"] != t.param("audioFormat").to_ascii_lowercase()
        || t.text.trim().is_empty()
        || chars > 50_000
        || t.reference_images != 0
        || t.reference_videos != 0
        || t.reference_audios > 16
        || t.has_mask
        || !t.only(&[
            "audioVoice",
            "audioFormat",
            "audioSpeed",
            "audioPitch",
            "audioVolume",
        ])
    {
        return None;
    }
    let number = |key, default: &str| {
        let raw = t.param(key);
        normalize::audio_value(if raw.is_empty() { default } else { raw }, key)
    };
    let speed = number("audioSpeed", "1")?;
    let pitch = number("audioPitch", "0")?;
    let volume = number("audioVolume", "1")?;
    let selected = if speed == "1" && pitch == "0" && volume == "1" && t.reference_audios == 0 {
        r
    } else {
        let tier = entries(r, "advancedRates").find(|v| {
            v["audioSpeed"] == speed
                && v["audioPitch"] == pitch
                && v["audioVolume"] == volume
                && v["referenceAudios"] == t.reference_audios
        })?;
        if tier["samePrice"] == true { r } else { tier }
    };
    let unit = selected["pointsPerThousand"].as_i64()?;
    let cost = selected["apiCostMicrosPerThousand"].as_i64()?;
    Some((
        (unit * chars + 999) / 1000,
        format!(
            "{voice}，{chars} 字符 · {unit} 积分/千字符，语速 {speed}、音高 {pitch}、音量 {volume}"
        ),
        json!({"audioVoice":voice,"audioFormat":r["format"],"audioSpeed":speed,"audioPitch":pitch,"audioVolume":volume,
            "textCharacters":chars,"pointsPerThousand":unit,"apiCostMicrosPerThousand":cost,"apiCostMicros":(cost*chars+999)/1000}),
    ))
}

pub(super) fn match_row(t: &Target, rate: &Value) -> Option<(i64, String, Value)> {
    if t.model_key.trim() != rate["modelKey"].as_str()? || !matches!(t.param("count"), "" | "1") {
        return None;
    }
    match t.kind.as_str() {
        "image" => image(t, rate),
        "video" => video(t, rate),
        "audio" => audio(t, rate),
        _ => None,
    }
}

/// 返回同一档报价与内部成本。调用方仅向成员展示积分字段。
pub async fn quote(db: &Database, t: &Target) -> Result<(Kind, Value)> {
    t.validate()?;
    let kind = Kind::MEDIA
        .into_iter()
        .find(|k| k.label() == t.kind)
        .ok_or_else(|| AppError::bad_request("生成类别无效"))?;
    let rates = kind.load(db).await?;
    let (points, _, mut details) = entries(&rates, "items")
        .find_map(|r| match_row(t, r))
        .ok_or_else(|| AppError::bad_request("该模型、参数或参考素材组合未配置费率"))?;
    let fields = details.as_object_mut().unwrap();
    for (name, v) in [
        ("resolution", json!("")),
        ("pointsPerSecond", json!(0)),
        ("durationMs", json!(0)),
    ] {
        fields.entry(name).or_insert(v);
    }
    details["modelKey"] = json!(t.model_key);
    details["kind"] = json!(t.kind);
    details["rateRevision"] = rates["revision"].clone();
    details["points"] = json!(points);
    details["referenceImages"] = json!(t.reference_images);
    details["referenceVideos"] = json!(t.reference_videos);
    details["referenceAudios"] = json!(t.reference_audios);
    Ok((kind, details))
}

pub async fn estimate(db: &Database, targets: &[Target], team: bool) -> Result<Value> {
    let mut rates = BTreeMap::new();
    for k in Kind::MEDIA {
        if targets.iter().any(|t| t.kind == k.label()) {
            let doc = k.load(db).await?;
            for row in entries(&doc, "items") {
                if let Some(key) = row["modelKey"].as_str() {
                    rates
                        .entry((k.label(), key.to_owned()))
                        .or_insert_with(Vec::new)
                        .push(row.clone());
                }
            }
        }
    }
    let mut amount = 0_i64;
    let mut priced = 0;
    let mut items = Vec::with_capacity(targets.len());
    let notice = if team {
        "生成前需再次确认"
    } else {
        "仅作预估，不扣积分"
    };
    for target in targets {
        target.validate()?;
        let rows = rates.get(&(target.kind.as_str(), target.model_key.trim().to_owned()));
        let quote = rows.and_then(|rows| rows.iter().find_map(|r| match_row(target, r)));
        match quote {
            Some((p, basis, _)) => {
                amount = amount
                    .checked_add(p)
                    .filter(|n| *n <= 9_007_199_254_740_991)
                    .ok_or_else(|| AppError::bad_request("合计积分超出范围"))?;
                priced += 1;
                items.push(
                    json!({"amount":p,"label":format!("预览 {p} 积分"),"basis":basis,
                    "text":format!("积分预览 {p} 积分（{basis}），{notice}")}),
                );
            }
            None => items.push(
                json!({"amount":null,"label":"积分未配置","basis":"当前模型或参数尚未设置积分",
                "text":format!("当前模型或参数尚未设置积分，{notice}")}),
            ),
        }
    }
    let unknown = targets.len() - priced;
    let text = if unknown > 0 {
        format!("已配置部分 {amount} 积分，另有 {unknown} 项未配置，{notice}")
    } else {
        format!("预计 {amount} 积分，{notice}")
    };
    Ok(
        json!({"items":items,"summary":{"amount":amount,"priced":priced,"unknown":unknown,"text":text}}),
    )
}
