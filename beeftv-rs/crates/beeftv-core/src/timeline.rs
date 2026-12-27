//! 个人与团队共用的时间线导出计划。素材标识只参与输入映射，不打开文件或执行渲染命令。
use serde_json::{Value, json};
fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
pub fn timestamp(ms: i64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

use std::collections::{HashMap, HashSet};

const MAX: i64 = 43_200_000;
type Check<T> = Result<T, &'static str>;

fn array<'a>(v: &'a Value, key: &str) -> Check<&'a [Value]> {
    match &v[key] {
        Value::Null => Ok(&[]),
        Value::Array(values) => Ok(values),
        _ => Err("时间线列表格式错误"),
    }
}
fn number(v: &Value, key: &str) -> Check<i64> {
    if v[key].is_null() {
        return Ok(0);
    }
    v[key]
        .as_i64()
        .filter(|n| (0..=MAX).contains(n))
        .ok_or("时间线数值无效")
}
fn boolean(v: &Value, default: bool) -> Check<bool> {
    if v.is_null() {
        return Ok(default);
    }
    v.as_bool().ok_or("时间线参数应为布尔值")
}
fn id(value: &Value) -> Check<&str> {
    let id = string(value).trim();
    if id.is_empty() || id.contains(['\\', '/', '?', '#']) || id.chars().any(char::is_control) {
        return Err("时间线素材或片段标识无效");
    }
    Ok(id)
}
pub fn output(req: &Value) -> Check<Value> {
    let primary = &req["options"];
    let saved = &req["timeline"]["output"];
    let mut out = json!({});
    for (key, default, min, max) in [
        ("width", 1920, 2, 7680),
        ("height", 1080, 2, 4320),
        ("fps", 30, 1, 120),
        ("sampleRate", 44100, 8000, 96000),
    ] {
        let mut n = number(primary, key)?;
        if n == 0 {
            n = number(saved, key)?
        }
        if n == 0 {
            n = default
        }
        if !(min..=max).contains(&n) || (matches!(key, "width" | "height") && n % 2 != 0) {
            return Err("时间线输出参数超出范围");
        }
        out[key] = json!(n);
    }
    out["burnSubtitles"] = json!(boolean(
        &primary["burnSubtitles"],
        boolean(&saved["burnSubtitles"], true)?
    )?);
    Ok(out)
}

fn source<'a>(
    clip: &'a Value,
    provided: bool,
    sources: &HashMap<&'a str, &'a Value>,
) -> Check<(&'a str, &'a Value)> {
    let direct = &clip["directMedia"];
    let key = string(&direct["storageKey"]).trim();
    let resource = key.strip_prefix("resource:").unwrap_or("").trim();
    if provided {
        for candidate in [
            string(&clip["nodeId"]).trim(),
            resource,
            if resource.is_empty() { "" } else { key },
            string(&direct["id"]).trim(),
        ] {
            if let Some(source) = sources.get(candidate) {
                return Ok((candidate, *source));
            }
        }
    } else if !resource.is_empty() && !resource.contains(['\\', '/', '?', '#']) {
        return Ok((resource, &Value::Null));
    }
    Err("时间线素材不存在或未指定")
}

fn gap(start: i64, end: i64) -> Value {
    json!({"kind":"gap","startMs":start,"durationMs":end-start,"volume":1,"hasAudio":false})
}

pub fn compile(req: &Value) -> Check<Value> {
    let timeline = &req["timeline"];
    if timeline["version"] != 2 {
        return Err("时间线版本不支持");
    }
    let output = output(req)?;
    let burn = output["burnSubtitles"] == true;
    let mut sources = HashMap::new();
    for row in array(req, "sources")? {
        if sources.insert(id(&row["id"])?, row).is_some() {
            return Err("时间线素材标识重复");
        }
    }
    let mut tracks = HashMap::new();
    for track in array(timeline, "tracks")? {
        if tracks
            .insert(
                id(&track["id"])?,
                (
                    boolean(&track["visible"], true)?,
                    boolean(&track["muted"], false)?,
                ),
            )
            .is_some()
        {
            return Err("时间线轨道标识重复");
        }
    }
    let mut end = number(timeline, "durationMs")?;
    let mut seen = HashSet::new();
    let (mut visual, mut audio, mut subtitles) = (vec![], vec![], vec![]);
    for clip in array(timeline, "clips")? {
        let clip_id = id(&clip["id"])?;
        if !seen.insert(clip_id) {
            return Err("时间线片段标识重复");
        }
        let (visible, muted) = if tracks.is_empty() {
            (true, false)
        } else {
            *tracks
                .get(string(&clip["trackId"]))
                .ok_or("时间线轨道不存在")?
        };
        if !visible {
            continue;
        }
        let start = number(clip, "startMs")?;
        let duration = number(clip, "durationMs")?;
        let offset = number(clip, "sourceStartMs")?;
        if duration == 0 || start + duration > MAX {
            return Err("时间线片段时长无效");
        }
        end = end.max(start + duration);
        let volume = clip
            .get("volume")
            .map_or(Some(1.), Value::as_f64)
            .filter(|n| *n >= 0.)
            .ok_or("片段音量无效")?;
        let kind = string(&clip["kind"]);
        let mut item = json!({"clipId":clip_id,"startMs":start,"durationMs":duration});
        if kind == "subtitle" {
            let text = string(&clip["text"]).trim();
            if text.is_empty() {
                return Err("字幕片段内容为空");
            }
            if burn {
                item["text"] = json!(text);
                subtitles.push(item);
            }
            continue;
        }
        if !matches!(kind, "audio" | "image" | "video") {
            return Err("时间线包含不支持的片段类型");
        }
        let (key, meta) = source(clip, !req["sources"].is_null(), &sources)?;
        let available = number(meta, "durationMs")?;
        if kind != "image" && available > 0 && offset + duration > available + 100 {
            return Err("素材时长不足，请调整裁剪范围");
        }
        item["sourceId"] = json!(key);
        item["volume"] = json!(volume);
        if muted {
            item["muted"] = json!(true)
        }
        if kind == "audio" || offset > 0 {
            item["sourceStartMs"] = json!(offset)
        }
        for field in ["fadeInMs", "fadeOutMs"] {
            let fade = number(clip, field)?;
            if fade > 0 {
                item[field] = json!(fade)
            }
        }
        let has_audio = boolean(&meta["hasAudio"], true)?;
        if kind == "audio" {
            if !has_audio {
                return Err("独立音频素材没有可用音轨");
            }
            audio.push(item);
        } else {
            if kind == "video" && !boolean(&meta["hasVideo"], true)? {
                return Err("视频素材没有可用画面");
            }
            item["kind"] = json!(kind);
            item["hasAudio"] = json!(kind == "video" && !muted && has_audio);
            visual.push(item);
        }
    }
    if visual.is_empty() && audio.is_empty() {
        return Err("时间线没有可导出的音视频或图片");
    }
    for list in [&mut visual, &mut audio, &mut subtitles] {
        list.sort_by(|a, b| {
            a["startMs"]
                .as_i64()
                .cmp(&b["startMs"].as_i64())
                .then_with(|| string(&a["clipId"]).cmp(string(&b["clipId"])))
        });
    }
    let mut segments = vec![];
    let mut cursor = 0;
    for clip in visual {
        let start = number(&clip, "startMs")?;
        if start < cursor {
            return Err("时间线画面片段重叠");
        }
        if start > cursor {
            segments.push(gap(cursor, start))
        }
        cursor = start + number(&clip, "durationMs")?;
        segments.push(clip);
    }
    if end > cursor {
        segments.push(gap(cursor, end))
    }
    let mut srt = String::new();
    for (i, line) in subtitles.iter().enumerate() {
        let start = number(line, "startMs")?;
        let stop = start + number(line, "durationMs")?;
        srt.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            timestamp(start),
            timestamp(stop),
            string(&line["text"])
        ));
    }
    let mut plan = json!({"version":1,"output":output,"durationMs":end,"segments":segments,"audio":audio,"subtitles":subtitles});
    if !srt.is_empty() {
        plan["subtitleSrt"] = json!(srt)
    }
    Ok(plan)
}

/// 实际渲染仅使用计划中可见片段的工作区资源，不能接受浏览器提交的文件路径。
pub fn render_sources(plan: &Value) -> Check<Vec<Value>> {
    let mut found = HashSet::new();
    let mut sources = Vec::new();
    for field in ["segments", "audio"] {
        for row in array(plan, field)? {
            let kind = if field == "audio" {
                "audio"
            } else {
                string(&row["kind"])
            };
            if kind == "gap" {
                continue;
            }
            let rid = id(&row["sourceId"])?;
            if !matches!(kind, "video" | "image" | "audio")
                || rid.contains(':')
                || matches!(rid, "." | "..")
            {
                return Err("时间线资源标识或类型无效");
            }
            if found.insert((rid, kind)) {
                sources.push(json!({"kind":kind,"resourceId":rid}));
            }
        }
    }
    if sources.is_empty() {
        return Err("没有可导出内容");
    }
    Ok(sources)
}
