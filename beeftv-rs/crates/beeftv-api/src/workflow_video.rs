//! 只接收工作区资源编号。逐段标准化后再拼接，避免同时启动多个解码器。

use crate::{
    AppState,
    routes_canvas_workflows::definition::{MAX_DURATION_MS, crop, trim_range},
    routes_resources::serve_resource,
};
use axum::http::HeaderMap;
use beeftv_db::{models::CanvasWorkflowRunRow, repo};
use beeftv_media::{
    ffmpeg::resolve_ffmpeg,
    probe::{MediaMetadata, VIDEO_CONTAINERS, probe_video},
    storage::StreamingWriter,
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
};
use uuid::Uuid;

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

async fn process_image(
    state: &AppState,
    node: &Value,
    id: &str,
    dir: &Path,
) -> Result<(PathBuf, MediaMetadata), String> {
    let r = repo::get_resource(state.db.pool(), &state.workspace_id, id)
        .await
        .map_err(|_| "读取图片失败")?
        .filter(|r| r.kind == "image" && r.status == "ready")
        .ok_or("工作区图片不可用")?;
    let data = beeftv_tasks::worker::team_media::source(&state.db, &state.storage, &r)
        .await
        .map_err(|_| "图片文件不可用")?;
    let cfg = node["config"].clone();
    let resize = node["operationId"] == "image.resize";
    let (data, width, height) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        use image::imageops::FilterType;
        let reader = image::ImageReader::new(std::io::Cursor::new(&data))
            .with_guessed_format()
            .map_err(|_| "图片格式不可用")?;
        let (w, h) = reader.into_dimensions().map_err(|_| "无法读取图片尺寸")?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
            return Err("图片过大或已损坏".into());
        }
        let img = image::load_from_memory(&data).map_err(|_| "工作流图片解码失败")?;
        let result = if resize {
            let edge = cfg["longEdge"]
                .as_f64()
                .filter(|v| (16.0..=4096.0).contains(v) && v.fract() == 0.)
                .ok_or("图片长边无效")? as u32;
            let method = match cfg["algorithm"].as_str() {
                Some("nearest") => FilterType::Nearest,
                Some("bilinear") => FilterType::Triangle,
                _ => FilterType::CatmullRom,
            };
            img.resize(edge, edge, method)
        } else {
            let (x, y, w, h) = crop(&cfg, w, h, false).map_err(|e| e.message)?;
            img.crop_imm(x, y, w, h)
        };
        let mut data = std::io::Cursor::new(Vec::new());
        result
            .write_to(&mut data, image::ImageFormat::Png)
            .map_err(|_| "图片编码失败")?;
        Ok((
            data.into_inner(),
            result.width() as i32,
            result.height() as i32,
        ))
    })
    .await
    .map_err(|_| "图片处理失败")??;
    let path = dir.join("processed.png");
    fs::write(&path, data)
        .await
        .map_err(|_| "写入图片处理结果失败")?;
    Ok((
        path,
        MediaMetadata {
            width,
            height,
            ..Default::default()
        },
    ))
}

async fn process_video(
    state: &AppState,
    node: &Value,
    id: &str,
    dir: &Path,
) -> Result<(PathBuf, MediaMetadata), String> {
    let clip = prepare_clip(state, id, dir.join("source"), None).await?;
    if clip.duration_ms > MAX_DURATION_MS {
        return Err("工作流视频超出可处理时长".into());
    }
    let mut cmd = ffmpeg()?;
    cmd.args([
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        VIDEO_CONTAINERS,
        "-i",
    ])
    .arg(&clip.path)
    .args([
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-threads",
        "1",
    ]);
    let cfg = &node["config"];
    let metadata = &clip.metadata;
    let out = match node["operationId"].as_str() {
        Some("video.crop") => {
            let (x, y, w, h) = crop(cfg, metadata.width as u32, metadata.height as u32, true)
                .map_err(|e| e.message)?;
            cmd.args([
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-vf",
                &format!("crop={w}:{h}:{x}:{y}"),
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ]);
            dir.join("cropped.mp4")
        }
        Some("video.frame") => {
            let seconds = cfg["seconds"].as_f64().unwrap_or(0.0);
            if seconds < 0.0 || seconds * 1000. >= clip.duration_ms as f64 {
                return Err("截帧时间已超出视频时长".into());
            }
            cmd.args([
                "-map",
                "0:v:0",
                "-ss",
                &format!("{seconds:.3}"),
                "-frames:v",
                "1",
                "-an",
                "-f",
                "image2",
                "-c:v",
                "png",
            ]);
            dir.join("frame.png")
        }
        Some("video.audio") => {
            if !metadata.has_audio {
                return Err("该视频没有音轨".into());
            }
            cmd.args([
                "-map",
                "0:a:0",
                "-vn",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ]);
            dir.join("track.m4a")
        }
        _ => return Err("不支持的媒体操作".into()),
    };
    run_ffmpeg(&mut cmd, &out).await?;
    let mut info = if node["mediaType"] == "image" {
        beeftv_media::probe::probe_local(&out).await
    } else {
        probe_video(&out).await
    }
    .map_err(|_| "未能核实视频处理结果")?;
    if node["mediaType"] == "audio" {
        if !info.has_audio || info.has_video || info.duration_ms == 0 {
            return Err("未能提取有效音轨".into());
        }
    } else if !info.has_video || info.width <= 0 || info.height <= 0 {
        return Err("未能读取处理后的画面".into());
    }
    if node["mediaType"] == "image" {
        info.duration_ms = 0;
    }
    Ok((out, info))
}

// 执行器可能在取消时中断渲染作业。只交出待发布的临时文件，最终重命名
// 由负责写回的调度器执行，不能因作业句柄被释放留下半份结果。
pub(super) struct Staged {
    id: String,
    writer: StreamingWriter,
    metadata: MediaMetadata,
}

impl Staged {
    pub(super) async fn finish(self) -> Result<(Value, repo::CreateResourceInput), String> {
        let stored = self
            .writer
            .finish()
            .await
            .map_err(|_| "保存工作流资源失败")?;
        let value = json!({"mediaType":stored.kind,"resourceId":self.id});
        let input = repo::CreateResourceInput {
            id: Some(self.id),
            kind: stored.kind,
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: stored.mime_type,
            size: stored.size,
            width: self.metadata.width.into(),
            height: self.metadata.height.into(),
            duration_ms: self.metadata.duration_ms,
            etag: stored.etag,
        };
        Ok((value, input))
    }
}

pub(super) async fn discard(state: &AppState, input: &repo::CreateResourceInput) {
    let Some(id) = input.id.as_deref() else {
        return;
    };
    // 提交结果不明时不删原件。每个执行尝试的物理键独立，只回收本次未登记的文件。
    match repo::get_resource(state.db.pool(), &state.workspace_id, id).await {
        Ok(Some(row)) if row.object_key == input.object_key => return,
        Err(_) => {
            tracing::warn!("工作流资源提交状态待核对，已保留文件");
            return;
        }
        _ => {}
    }
    if state
        .storage
        .check_owned_object(&state.workspace_id, &input.object_key)
        .await
        .is_err()
        || state
            .storage
            .delete_object(&input.object_key)
            .await
            .is_err()
    {
        tracing::warn!("未能清理工作流未发布的文件");
    }
}

async fn stage_result(
    state: &AppState,
    path: &Path,
    kind: &str,
) -> Result<StreamingWriter, String> {
    let (filename, mime) = match kind {
        "image" => ("workflow.png", "image/png"),
        "audio" => ("workflow.m4a", "audio/mp4"),
        _ => ("workflow.mp4", "video/mp4"),
    };
    let mut writer = state
        .storage
        .begin_stream_write(
            &state.workspace_id,
            &format!("wf-{}", Uuid::new_v4()),
            Some(filename),
            Some(mime),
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
    Ok(writer)
}

pub(super) async fn execute(
    state: &AppState,
    row: &CanvasWorkflowRunRow,
    node: &Value,
    sources: &[Value],
) -> Result<super::StepProduct, String> {
    let step = node["id"].as_str().ok_or("没有步骤编号")?;
    // 若在资源落库和步骤提交之间重启，复用该运行步骤的产物。
    let kind = node["mediaType"].as_str().ok_or("缺少输出类型")?;
    let id = format!(
        "wf-{}",
        beeftv_core::password::sha256_hex(&format!("{}:{}:{step}", state.workspace_id, row.id))
    );
    if let Some(resource) = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await
        .map_err(|_| "无法读取原步骤产物")?
    {
        if resource.kind != kind || resource.status != "ready" {
            return Err("原工作流产物已不可用".into());
        }
        return Ok(super::StepProduct::Ready(
            json!({"mediaType":kind,"resourceId":id}),
        ));
    }
    // 与生成任务保持相同的获取顺序。等待名额期间若已暂停，不能启动新渲染或占用名额。
    let (worker, slot) = loop {
        let mut listener = super::Subscription::new(state);
        let worker = state
            .worker
            .local_step_permit()
            .await
            .map_err(|_| "处理服务已关闭")?;
        let slot = beeftv_media::ffmpeg::transcode_permit().await;
        if !super::local_step_paused(state, row, step).await? {
            break (worker, slot);
        }
        drop((worker, slot));
        let paused = std::collections::HashMap::from([(row.id.clone(), 0)]);
        let _ = tokio::time::timeout(super::POLL_INTERVAL, listener.wait(&paused)).await;
    };
    let dir = state
        .db
        .data_dir()
        .join(format!(".workflow-{}", Uuid::new_v4()));
    fs::create_dir(&dir)
        .await
        .map_err(|_| "创建工作流视频临时目录失败")?;
    let scratch = Scratch(dir);
    let render = tokio::time::timeout(Duration::from_secs(3600), async {
        if matches!(
            node["operationId"].as_str(),
            Some("video.trim" | "video.merge")
        ) {
            return render(state, node, sources, &scratch.0).await;
        }
        let [source] = sources else {
            return Err("此操作只能使用一个输入".into());
        };
        let id = source["resourceId"].as_str().ok_or("原素材缺失")?;
        if matches!(
            node["operationId"].as_str(),
            Some("image.crop" | "image.resize")
        ) {
            process_image(state, node, id, &scratch.0).await
        } else {
            process_video(state, node, id, &scratch.0).await
        }
    });
    tokio::pin!(render);
    let (path, metadata) = loop {
        tokio::select! {
            result = &mut render => break result.map_err(|_| "工作流视频处理超时")??,
            _ = tokio::time::sleep(super::POLL_INTERVAL) => {
                super::local_step_paused(state, row, step).await?;
            }
        }
    };
    drop(slot);
    let writer = stage_result(state, &path, kind).await?;
    super::local_step_paused(state, row, step).await?;
    Ok(super::StepProduct::Rendered(
        Box::new(Staged {
            id,
            writer,
            metadata,
        }),
        worker,
    ))
}
