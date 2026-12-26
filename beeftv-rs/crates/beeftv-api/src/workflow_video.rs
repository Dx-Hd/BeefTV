//! 只接收工作区资源编号。逐段标准化后再拼接，避免同时启动多个解码器。

use crate::{
    AppState,
    routes_canvas_workflows::definition::{MAX_DURATION_MS, trim_range},
    routes_resources::{persist_resource, serve_resource},
};
use axum::http::HeaderMap;
use beeftv_db::{models::CanvasWorkflowRunRow, repo};
use beeftv_media::{
    ffmpeg::resolve_ffmpeg,
    probe::{MediaMetadata, VIDEO_CONTAINERS, probe_video},
    storage::StoredObject,
};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};
use uuid::Uuid;

static VIDEO_SLOT: Semaphore = Semaphore::const_new(1);

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::fs::remove_dir_all(&self.0).is_err() {
            tracing::warn!("工作流视频临时目录清理失败");
        }
    }
}

struct Clip {
    path: PathBuf,
    metadata: MediaMetadata,
    start_ms: i64,
    duration_ms: i64,
}

async fn prepare_clip(
    state: &AppState,
    id: &str,
    temp_path: PathBuf,
    range: Option<(i64, i64)>,
) -> Result<Clip, String> {
    let resource = repo::get_resource(state.db.pool(), &state.workspace_id, id)
        .await
        .map_err(|_| "读取视频记录失败")?
        .filter(|item| item.kind == "video" && item.status == "ready")
        .ok_or("找不到可用的工作区视频")?;
    let path = if resource.provider == "s3" {
        let response = serve_resource(state, id, &HeaderMap::new(), true)
            .await
            .map_err(|_| "读取对象存储视频失败")?;
        let mut stream = response.into_body().into_data_stream();
        let mut file = fs::File::create(&temp_path)
            .await
            .map_err(|_| "无法缓存视频")?;
        let mut size = 0;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|_| "读取对象存储视频中断")?;
            size += bytes.len() as i64;
            if size > resource.size {
                return Err("对象存储视频与原始记录不符".into());
            }
            file.write_all(&bytes)
                .await
                .map_err(|_| "写入视频缓存失败")?;
        }
        if size != resource.size {
            return Err("对象存储视频未完整下载".into());
        }
        file.flush().await.map_err(|_| "保存视频缓存失败")?;
        temp_path
    } else {
        state
            .storage
            .resolve_path(&resource.object_key)
            .map_err(|_| "视频存储路径无效")?
    };
    let metadata = probe_video(&path).await.map_err(|err| err.to_string())?;
    if !metadata.has_video
        || metadata.width <= 0
        || metadata.height <= 0
        || metadata.duration_ms <= 0
    {
        return Err("缺少可用视频轨道或时长信息".into());
    }
    let (start_ms, end_ms) = range.unwrap_or((0, metadata.duration_ms));
    if end_ms > metadata.duration_ms {
        return Err("裁剪结束时间不能超过视频时长".into());
    }
    Ok(Clip {
        path,
        metadata,
        start_ms,
        duration_ms: end_ms - start_ms,
    })
}

fn ffmpeg() -> Result<Command, String> {
    let mut cmd = Command::new(resolve_ffmpeg().map_err(|err| err.to_string())?);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-filter_threads",
            "1",
            "-threads",
            "1",
        ]);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    Ok(cmd)
}

async fn run_ffmpeg(cmd: &mut Command, output: &Path) -> Result<(), String> {
    let status = cmd
        .arg(output)
        .status()
        .await
        .map_err(|_| "启动 FFmpeg 失败")?;
    if !status.success() {
        return Err("视频处理失败，请确认源文件完整且 FFmpeg 支持 H.264 和 AAC".into());
    }
    Ok(())
}

async fn encode_clip(
    clip: &Clip,
    output: &Path,
    width: i32,
    height: i32,
    audio: bool,
) -> Result<(), String> {
    let mut cmd = ffmpeg()?;
    cmd.args([
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        VIDEO_CONTAINERS,
        "-ss",
        &format!("{:.3}", clip.start_ms as f64 / 1000.0),
        "-i",
    ])
    .arg(&clip.path);
    if audio && !clip.metadata.has_audio {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=channel_layout=stereo:sample_rate=44100",
        ]);
    }
    let vf = format!(
        "fps=30,scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1"
    );
    cmd.args([
        "-map",
        "0:v:0",
        "-vf",
        &vf,
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-pix_fmt",
        "yuv420p",
        "-threads:v",
        "1",
        "-map_metadata",
        "-1",
        "-t",
        &format!("{:.3}", clip.duration_ms as f64 / 1000.0),
    ]);
    if audio {
        let source = if clip.metadata.has_audio {
            "0:a:0"
        } else {
            "1:a:0"
        };
        // 分段 AAC 各有编码延迟，直接拼接会在切点出现倒退时间戳。中间段使用 PCM，最终只编码一次。
        let codec = if output.extension().is_some_and(|s| s == "mov") {
            "pcm_s16le"
        } else {
            "aac"
        };
        cmd.args([
            "-map",
            source,
            "-c:a",
            codec,
            "-ar",
            "44100",
            "-ac",
            "2",
            "-af",
            "aresample=44100:async=1:first_pts=0,apad",
        ]);
    }
    cmd.args(["-movflags", "+faststart"]);
    run_ffmpeg(&mut cmd, output).await
}

async fn render(
    state: &AppState,
    node: &Value,
    videos: &[Value],
    scratch: &Path,
) -> Result<(PathBuf, MediaMetadata), String> {
    let range = match node["operationId"].as_str() {
        Some("video.trim") if videos.len() == 1 => {
            Some(trim_range(&node["config"]).map_err(|err| err.message)?)
        }
        Some("video.merge") if videos.len() >= 2 => None,
        _ => return Err("视频步骤缺少已保存的视频输入".into()),
    };
    let mut clips = Vec::with_capacity(videos.len());
    let mut duration_ms = 0;
    for (index, video) in videos.iter().enumerate() {
        let id = video["resourceId"].as_str().ok_or("视频输入未保存")?;
        let path = scratch.join(format!("source-{index}"));
        let clip = prepare_clip(state, id, path, range)
            .await
            .map_err(|msg| format!("第 {} 个视频：{msg}", index + 1))?;
        if clip.duration_ms > MAX_DURATION_MS - duration_ms {
            return Err("视频总时长超出工作流支持范围".into());
        }
        duration_ms += clip.duration_ms;
        clips.push(clip);
    }
    let audio = clips.iter().any(|clip| clip.metadata.has_audio);
    let first = &clips[0].metadata;
    let width = (first.width + 1) / 2 * 2;
    let height = (first.height + 1) / 2 * 2;
    let mut manifest = String::new();
    let extension = if clips.len() > 1 { "mov" } else { "mp4" };
    for (index, clip) in clips.iter().enumerate() {
        let name = format!("clip-{index}.{extension}");
        encode_clip(clip, &scratch.join(&name), width, height, audio).await?;
        manifest.push_str(&format!(
            "file '{name}'\nduration {:.3}\n",
            clip.duration_ms as f64 / 1000.0
        ));
    }
    let output = if clips.len() == 1 {
        scratch.join("clip-0.mp4")
    } else {
        let list = scratch.join("clips.txt");
        fs::write(&list, manifest)
            .await
            .map_err(|_| "无法保存拼接顺序")?;
        let mut cmd = ffmpeg()?;
        cmd.args([
            "-protocol_whitelist",
            "file",
            "-f",
            "concat",
            "-safe",
            "1",
            "-i",
        ])
        .arg(list)
        .args(["-c:v", "copy", "-c:a", "aac", "-movflags", "+faststart"]);
        let merged = scratch.join("merged.mp4");
        run_ffmpeg(&mut cmd, &merged).await?;
        merged
    };
    let metadata = probe_video(&output)
        .await
        .map_err(|_| "无法读取视频处理结果")?;
    if !metadata.has_video
        || (audio && !metadata.has_audio)
        || metadata.duration_ms <= 0
        || metadata.duration_ms.abs_diff(duration_ms) > 250
    {
        return Err("视频处理结果轨道或时长不完整".into());
    }
    Ok((output, metadata))
}

async fn store_result(state: &AppState, id: &str, path: &Path) -> Result<StoredObject, String> {
    let mut writer = state
        .storage
        .begin_stream_write(
            &state.workspace_id,
            id,
            Some("workflow.mp4"),
            Some("video/mp4"),
        )
        .await
        .map_err(|_| "无法创建视频资源")?;
    let mut file = fs::File::open(path)
        .await
        .map_err(|_| "读取视频处理结果失败")?;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let size = file
            .read(&mut buffer)
            .await
            .map_err(|_| "读取视频处理结果失败")?;
        if size == 0 {
            break;
        }
        writer
            .write_chunk(&buffer[..size])
            .await
            .map_err(|_| "写入视频资源失败")?;
    }
    writer.finish().await.map_err(|_| "保存视频资源失败".into())
}

pub(super) async fn execute(
    state: &AppState,
    row: &CanvasWorkflowRunRow,
    node: &Value,
    videos: &[Value],
) -> Result<Value, String> {
    let _slot = VIDEO_SLOT
        .acquire()
        .await
        .map_err(|_| "视频处理服务已关闭")?;
    if !super::is_current(state, row).await? {
        return Err("工作流已取消".into());
    }
    let dir = state
        .db
        .data_dir()
        .join(format!(".workflow-{}", Uuid::new_v4()));
    fs::create_dir(&dir)
        .await
        .map_err(|_| "创建工作流视频临时目录失败")?;
    let scratch = Scratch(dir);
    let render = tokio::time::timeout(
        Duration::from_secs(3600),
        render(state, node, videos, &scratch.0),
    );
    tokio::pin!(render);
    let (path, metadata) = loop {
        tokio::select! {
            result = &mut render => break result.map_err(|_| "工作流视频处理超时")??,
            _ = tokio::time::sleep(super::POLL_INTERVAL) => {
                if !super::is_current(state, row).await? {
                    return Err("工作流已取消".into());
                }
            }
        }
    };
    let id = Uuid::new_v4().to_string();
    let stored = store_result(state, &id, &path).await?;
    match super::is_current(state, row).await {
        Ok(true) => {}
        result => {
            let _ = state.storage.delete_object(&stored.object_key).await;
            return Err(result.err().unwrap_or_else(|| "工作流已取消".into()));
        }
    }
    let resource = persist_resource(
        state,
        &id,
        stored,
        metadata.width.into(),
        metadata.height.into(),
        metadata.duration_ms,
    )
    .await
    .map_err(|_| "保存视频处理结果失败，请检查存储服务")?;
    Ok(json!({ "mediaType": "video", "resourceId": resource.id }))
}
