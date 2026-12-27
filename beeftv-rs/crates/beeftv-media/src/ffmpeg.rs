//! 1:1 复刻原 Go `backend/internal/mediatools/ffmpeg.go`。
//!
//! 查找优先级：
//! 1. 显式环境变量（`CANVAS_FFMPEG_PATH` / `CANVAS_FFPROBE_PATH`）
//! 2. 随包目录（`agent-host/media-runtime`、`media-runtime`、macOS `Resources/agent-host/media-runtime`）
//! 3. 系统 `PATH`

use std::env;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const FFMPEG_PATH_ENV: &str = "CANVAS_FFMPEG_PATH";
pub const FFPROBE_PATH_ENV: &str = "CANVAS_FFPROBE_PATH";

/// Share the expensive decoder budget across all workspaces, thumbnails,
/// compatibility copies, timeline renders and workflow edits.
pub async fn transcode_permit() -> tokio::sync::SemaphorePermit<'static> {
    static SLOTS: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| {
        let limit = env::var("CANVAS_TRANSCODE_CONCURRENCY")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| (1..=4).contains(n))
            .unwrap_or(1);
        tokio::sync::Semaphore::new(limit)
    });
    SLOTS.acquire().await.expect("transcode slots never close")
}

#[derive(Debug, Error)]
pub enum MediaToolError {
    #[error("视频处理工具不可用，请重新安装应用")]
    ToolNotFound,
    #[error("媒体文件无法读取")]
    FileUnreadable,
    #[error("无法检查媒体，请确认素材完整且媒体工具可用")]
    ProbeFailed,
    #[error("无法解析媒体检查结果")]
    ProbeParseFailed,
    #[error("媒体检查超时")]
    Timeout,
    #[error("无法生成兼容播放视频")]
    TranscodeFailed,
}

/// 仅解码独立的本地视频容器，不允许播放列表、网络协议和外部流引用。
pub async fn transcode_playback(source: &Path, output: &Path) -> Result<(), MediaToolError> {
    use std::{process::Stdio, time::Duration};
    let mut cmd = tokio::process::Command::new(resolve_ffmpeg()?);
    cmd.kill_on_drop(true).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .args(["-nostdin","-hide_banner","-loglevel","error","-n","-threads","2",
            "-protocol_whitelist","file","-format_whitelist",crate::probe::VIDEO_CONTAINERS,"-i"])
        .arg(source)
        .args(["-map","0:v:0","-map","0:a:0?","-map_metadata","-1","-map_chapters","-1",
            "-c:v","libx264","-preset","veryfast","-crf","23","-threads","2","-filter_threads","1",
            "-pix_fmt","yuv420p","-vf","scale=w='min(1920,iw)':h='min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
            "-c:a","aac","-b:a","128k","-movflags","+faststart","-f","mp4"])
        .arg(output);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let status = tokio::time::timeout(Duration::from_secs(15 * 60), cmd.status())
        .await
        .map_err(|_| MediaToolError::Timeout)?
        .map_err(|_| MediaToolError::ToolNotFound)?;
    if !status.success() {
        return Err(MediaToolError::TranscodeFailed);
    }
    let meta = crate::probe::probe_video(output).await?;
    if meta.video_codec != "h264" || meta.width <= 0 || meta.height <= 0 {
        return Err(MediaToolError::TranscodeFailed);
    }
    Ok(())
}

pub fn resolve_ffmpeg() -> Result<PathBuf, MediaToolError> {
    resolve_tool("ffmpeg", FFMPEG_PATH_ENV)
}

pub fn resolve_ffprobe() -> Result<PathBuf, MediaToolError> {
    resolve_tool("ffprobe", FFPROBE_PATH_ENV)
}

fn resolve_tool(name: &str, env_var: &str) -> Result<PathBuf, MediaToolError> {
    if let Ok(configured) = env::var(env_var) {
        let trimmed = configured.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    if let Ok(mut exe) = env::current_exe() {
        if let Ok(resolved) = std::fs::canonicalize(&exe) {
            exe = resolved;
        }
        if let Some(bundled) = bundled_tool(&exe, name) {
            return Ok(bundled);
        }
    }

    if let Some(found) = look_path(name) {
        return Ok(found);
    }

    Err(MediaToolError::ToolNotFound)
}

fn bundled_tool(executable: &Path, tool: &str) -> Option<PathBuf> {
    let mut dir = executable.parent()?;
    if dir.file_name().and_then(|n| n.to_str()) == Some("cli") {
        dir = dir.parent().unwrap_or(dir);
    }

    let mut media_dirs = vec![
        dir.join("agent-host").join("media-runtime"),
        dir.join("media-runtime"),
    ];

    if dir.file_name().and_then(|n| n.to_str()) == Some("MacOS")
        && let Some(contents) = dir.parent()
        && contents.file_name().and_then(|n| n.to_str()) == Some("Contents")
    {
        media_dirs.insert(
            0,
            contents
                .join("Resources")
                .join("agent-host")
                .join("media-runtime"),
        );
    }

    for media_dir in media_dirs {
        for candidate_name in [format!("{tool}.exe"), tool.to_string()] {
            let candidate = media_dir.join(candidate_name);
            if let Ok(meta) = std::fs::symlink_metadata(&candidate)
                && meta.is_file()
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn look_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    };

    for dir in env::split_paths(&path_var) {
        for cand in &candidates {
            let full = dir.join(cand);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}
