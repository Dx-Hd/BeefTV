//! Measurements and samples use one snapshot and the same half-open source interval.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

const PART_LIMIT: usize = 8 << 20;

pub(super) fn media_container(bytes: &[u8]) -> bool {
    bytes.get(4..8) == Some(b"ftyp")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"))
        || bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
        || [b"OggS".as_slice(), b"fLaC", b"ID3"]
            .iter()
            .any(|p| bytes.starts_with(p))
        || matches!(bytes,[0xff,b,..] if b & 0xe0==0xe0)
}

fn interval(start: i64, end: i64, seconds: f64) -> i64 {
    start + (seconds * 1000.0).clamp(0.0, (end - start) as f64) as i64
}

fn silence(log: &str, start: i64, end: i64) -> Vec<Value> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"silence_(start|end):\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?)")
            .unwrap()
    });
    let mut ranges = vec![];
    let mut open = None;
    let mut push = |from: i64, to: i64| {
        if to > from {
            ranges.push(json!({"startMs":from,"endMs":to}));
        }
    };
    for capture in PATTERN.captures_iter(log) {
        let Ok(seconds) = capture[2].parse::<f64>() else {
            continue;
        };
        let at = interval(start, end, seconds);
        if &capture[1] == "start" {
            open.get_or_insert(at);
        } else {
            push(open.take().unwrap_or(start), at);
        }
    }
    if let Some(from) = open {
        push(from, end)
    }
    ranges
}

fn metric(line: &str, name: &str) -> Option<f64> {
    line.split_once(name)?
        .1
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

pub(super) async fn measure(
    path: &Temp,
    result: &mut Value,
    start: i64,
    end: i64,
    facts: &MediaMetadata,
) -> Result<()> {
    let mut args = Vec::new();
    if facts.has_video {
        args.extend(["-vf", "blackdetect=d=0.15:pix_th=0.1"])
    }
    if facts.has_audio {
        args.extend(["-af", "volumedetect,silencedetect=noise=-35dB:d=0.12"])
    }
    args.extend(["-f", "null", "-"]);
    let bytes = run(path, &args, start, end - start, true).await?;
    let log = String::from_utf8_lossy(&bytes);
    let black = log
        .lines()
        .filter_map(|line| {
            let from = interval(start, end, metric(line, "black_start:")?);
            let to = interval(start, end, metric(line, "black_end:")?);
            (to > from).then(|| json!({"startMs":from,"endMs":to}))
        })
        .collect::<Vec<_>>();
    result["blackIntervals"] = Value::Array(black);
    if facts.has_audio {
        result["silenceIntervals"] = Value::Array(silence(&log, start, end));
        result["silenceDetection"] =
            json!({"noiseDb":-35,"minimumDurationMs":120,"timestampKind":"source_time"});
        for (name, tag) in [("meanDb", "mean_volume:"), ("peakDb", "max_volume:")] {
            if let Some(db) = log.lines().rev().find_map(|line| metric(line, tag)) {
                result[name] = json!(db);
            }
        }
    }
    result["note"] = json!(
        "黑屏可能是有意设计。音轨和音量不能证明声音内容。静音区间使用原素材时间，仅标记当前区间的候选停顿，请听取音频后确认切点。"
    );
    Ok(())
}

pub(super) fn check_size(parts: &[Value]) -> Result<()> {
    let total: usize = parts
        .iter()
        .map(|part| text(part, "data").len() / 4 * 3)
        .sum();
    if total > PART_LIMIT {
        return Err(issue(
            412,
            "media_part_too_large",
            "媒体证据总量超过 8 MiB，请缩短区间或减少模式",
        ));
    }
    Ok(())
}

pub(super) async fn bundle(
    path: &Temp,
    source: &Value,
    e: &Value,
    facts: &MediaMetadata,
) -> Result<Value> {
    let invalid = || {
        issue(
            400,
            "invalid_media_evidence",
            "请指定明确的起止时间和 1 至 3 种不重复的证据模式",
        )
    };
    let start = e["startMs"].as_i64().ok_or_else(invalid)?;
    let end = e["endMs"].as_i64().ok_or_else(invalid)?;
    if start < 0 || end <= start || end - start > 15_000 || end > facts.duration_ms {
        return Err(issue(
            400,
            "invalid_media_interval",
            "证据区间必须在素材内且不超过 15 秒",
        ));
    }
    let mut modes = vec![];
    for m in e["modes"]
        .as_array()
        .filter(|v| (1..=3).contains(&v.len()))
        .ok_or_else(invalid)?
    {
        let mode = m
            .as_str()
            .filter(|v| matches!(*v, "frames" | "audio" | "video"))
            .ok_or_else(invalid)?;
        if modes.contains(&mode) {
            return Err(invalid());
        }
        modes.push(mode);
    }
    let mut result = Value::Null;
    for mode in &modes {
        let mut part = video_read(
            path,
            source.clone(),
            "media.inspect",
            &json!({"startMs":start,"endMs":end,"mode":mode}),
            facts,
        )
        .await?;
        if result.is_null() {
            result = part
        } else {
            let parts = result["content"].as_array_mut().ok_or_else(invalid)?;
            parts.append(part["content"].as_array_mut().ok_or_else(invalid)?);
            check_size(parts)?;
        }
    }
    if e["checks"] == true {
        measure(path, &mut result, start, end, facts).await?;
        modes.push("check");
    }
    result["evidence"] = json!(modes);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence_uses_source_time_for_partial_negative_and_unclosed_events() {
        let log = "silence_end: 0.125 silence_start: 2e-1 silence_end: 0.340 silence_start: 0.41";
        assert_eq!(
            json!(silence(log, 4000, 4600)),
            json!([
                {"startMs":4000,"endMs":4125},{"startMs":4200,"endMs":4340},{"startMs":4410,"endMs":4600}
            ])
        );
        assert_eq!(
            json!(silence("silence_start: -0.5 silence_end: 18.0", 200, 450)),
            json!([{"startMs":200,"endMs":450}])
        );
    }
}
