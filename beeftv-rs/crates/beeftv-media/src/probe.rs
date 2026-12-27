//! 1:1 复刻原 Go `backend/internal/mediatools/probe.go`。
//!
//! 仅允许检查已存在的本地普通文件，使用 `-protocol_whitelist file,pipe` 防止容器触发外网请求。

use crate::ffmpeg::{MediaToolError, resolve_ffprobe};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaMetadata {
    pub format_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub video_codec: String,
    pub width: i32,
    pub height: i32,
    pub duration_ms: i64,
    pub fps: f64,
    pub has_audio: bool,
    pub has_video: bool,
}

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    format: ProbeFormat,
}

#[derive(Deserialize)]
struct ProbeStream {
    #[serde(default)]
    codec_type: String,
    #[serde(default)]
    codec_name: String,
    #[serde(default)]
    width: i32,
    #[serde(default)]
    height: i32,
    #[serde(default)]
    avg_frame_rate: String,
    #[serde(default)]
    duration: String,
}

#[derive(Default, Deserialize)]
struct ProbeFormat {
    #[serde(default)]
    format_name: String,
    #[serde(default)]
    duration: String,
}

/// 工作流只读取独立视频文件，不允许播放列表或拼接清单引用其他本地文件。
pub const VIDEO_CONTAINERS: &str =
    "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,mpegts,mpeg,flv,ogg,asf";

pub async fn probe_video(path: impl AsRef<Path>) -> Result<MediaMetadata, MediaToolError> {
    probe_file(path.as_ref(), Some(VIDEO_CONTAINERS)).await
}

pub async fn probe_audio(path: impl AsRef<Path>) -> Result<MediaMetadata, MediaToolError> {
    probe_file(
        path.as_ref(),
        Some("wav,mp3,flac,ogg,aac,aiff,matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,asf,amr"),
    )
    .await
}

pub async fn probe_local(path: impl AsRef<Path>) -> Result<MediaMetadata, MediaToolError> {
    probe_file(path.as_ref(), None).await
}

async fn probe_file(path: &Path, formats: Option<&str>) -> Result<MediaMetadata, MediaToolError> {
    let meta = std::fs::metadata(path).map_err(|_| MediaToolError::FileUnreadable)?;
    if !meta.is_file() {
        return Err(MediaToolError::FileUnreadable);
    }

    let bin = resolve_ffprobe()?;
    let mut cmd = Command::new(bin);
    cmd.kill_on_drop(true);
    if let Some(formats) = formats {
        cmd.args(["-format_whitelist", formats]);
    }
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe",
        "-show_entries",
        "stream=codec_type,codec_name,width,height,avg_frame_rate,duration:format=duration,format_name",
        "-of",
        "json",
    ])
    .arg(path);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(Duration::from_secs(12), cmd.output())
        .await
        .map_err(|_| MediaToolError::Timeout)?
        .map_err(|_| MediaToolError::ProbeFailed)?;

    if !output.status.success() {
        return Err(MediaToolError::ProbeFailed);
    }

    parse_probe_json(&output.stdout)
}

pub fn parse_probe_json(bytes: &[u8]) -> Result<MediaMetadata, MediaToolError> {
    let parsed: ProbeOutput =
        serde_json::from_slice(bytes).map_err(|_| MediaToolError::ProbeParseFailed)?;

    let mut facts = MediaMetadata {
        duration_ms: parse_duration_ms(&parsed.format.duration),
        format_name: parsed.format.format_name,
        ..Default::default()
    };

    for stream in parsed.streams {
        if stream.codec_type == "audio" {
            facts.has_audio = true;
        }
        if stream.codec_type == "video" {
            if !facts.has_video {
                facts.video_codec = stream.codec_name;
            }
            facts.has_video = true;
            if facts.width == 0 {
                facts.width = stream.width;
                facts.height = stream.height;
            }
            if facts.fps == 0.0 {
                facts.fps = parse_frame_rate(&stream.avg_frame_rate);
            }
        }
        if facts.duration_ms == 0 {
            facts.duration_ms = parse_duration_ms(&stream.duration);
        }
    }

    Ok(facts)
}

pub fn parse_frame_rate(raw: &str) -> f64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if let Some((num_str, den_str)) = trimmed.split_once('/') {
        let Ok(num) = num_str.trim().parse::<f64>() else {
            return 0.0;
        };
        let Ok(den) = den_str.trim().parse::<f64>() else {
            return 0.0;
        };
        if num <= 0.0 || den <= 0.0 {
            return 0.0;
        }
        let fps = num / den;
        if fps.is_nan() || fps.is_infinite() {
            return 0.0;
        }
        return fps;
    }
    match trimmed.parse::<f64>() {
        Ok(fps) if fps > 0.0 && !fps.is_nan() && !fps.is_infinite() => fps,
        _ => 0.0,
    }
}

pub fn parse_duration_ms(raw: &str) -> i64 {
    let Ok(seconds) = raw.trim().parse::<f64>() else {
        return 0;
    };
    if seconds <= 0.0
        || seconds.is_nan()
        || seconds.is_infinite()
        || seconds >= (i64::MAX as f64) / 1000.0
    {
        return 0;
    }
    (seconds * 1000.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_payload() {
        let json = br#"{
            "streams": [
                {"codec_type": "video", "width": 1920, "height": 1080, "avg_frame_rate": "24000/1001"},
                {"codec_type": "audio", "duration": "12.345"}
            ],
            "format": {"format_name": "mov,mp4,m4a", "duration": "12.345"}
        }"#;
        let meta = parse_probe_json(json).unwrap();
        assert_eq!(meta.width, 1920);
        assert_eq!(meta.height, 1080);
        assert_eq!(meta.duration_ms, 12345);
        assert!((meta.fps - 23.976).abs() < 0.01);
        assert!(meta.has_video && meta.has_audio);
    }
}
