//! 超分只接受可核对的本地素材和真实媒体产物。视频探测与音轨补回共用受限临时目录。
use super::*;
use beeftv_media::{
    ffmpeg,
    probe::{self, MediaMetadata},
};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{fs, io::AsyncWriteExt, process::Command};

fn image_error() -> AppError {
    AppError::bad_request("超分图片须为可读取的 PNG、JPEG 或 WebP，原图不超过 3200 万像素")
}
fn video_error() -> AppError {
    AppError::bad_request("超分视频须为可读取的 MP4 或 MOV，最长 5 分钟，且已安装媒体处理工具")
}

async fn image_info(
    data: Vec<u8>,
    mime: String,
    output: bool,
) -> Result<(Vec<u8>, MediaMetadata), AppError> {
    tokio::task::spawn_blocking(move || {
        let reader = image::ImageReader::new(std::io::Cursor::new(&data))
            .with_guessed_format()
            .map_err(|_| image_error())?;
        if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp")
            || reader.format().map(|f| f.to_mime_type()) != Some(mime.as_str())
        {
            return Err(image_error());
        }
        let (w, h) = reader.into_dimensions().map_err(|_| image_error())?;
        let pixels = u64::from(w) * u64::from(h);
        if pixels == 0 || pixels > if output { 64 << 20 } else { 32 << 20 } {
            return Err(image_error());
        }
        if output {
            // 畸形上游响应不应以有效文件头冒充完整产物。
            image::load_from_memory(&data).map_err(|_| image_error())?;
        }
        Ok((
            data,
            MediaMetadata {
                width: w as i32,
                height: h as i32,
                ..Default::default()
            },
        ))
    })
    .await
    .map_err(AppError::internal)?
}

struct TempDir(PathBuf);

impl TempDir {
    async fn new(root: &Path) -> Result<Self, AppError> {
        let path = root.join(format!("upscale-{}", uuid::Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&path).await.map_err(AppError::internal)?;
        Ok(Self(path))
    }
    async fn write(&self, name: &str, data: &[u8]) -> Result<PathBuf, AppError> {
        let path = self.0.join(name);
        let mut file = fs::File::create_new(&path)
            .await
            .map_err(AppError::internal)?;
        file.write_all(data).await.map_err(AppError::internal)?;
        file.flush().await.map_err(AppError::internal)?;
        Ok(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        for file in ["source.mp4", "output.mp4", "merged.mp4"] {
            let _ = std::fs::remove_file(self.0.join(file));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

async fn video_info(path: &Path) -> Result<MediaMetadata, AppError> {
    let info = probe::probe_video(path).await.map_err(|_| video_error())?;
    if !info.has_video
        || info.width <= 0
        || info.height <= 0
        || !(1..=300_000).contains(&info.duration_ms)
        || !info
            .format_name
            .split(',')
            .any(|f| matches!(f, "mov" | "mp4"))
    {
        return Err(video_error());
    }
    Ok(info)
}

pub async fn inspect_upscale(
    root: &Path,
    resource: &ResourceRow,
    data: Vec<u8>,
    scale: i64,
) -> Result<(Vec<u8>, MediaMetadata), AppError> {
    let (data, info, base) = match resource.kind.as_str() {
        "image" => {
            let (data, info) = image_info(data, resource.mime_type.clone(), false).await?;
            let pixels = i64::from(info.width) * i64::from(info.height);
            (data, info, pixels * 4)
        }
        "video"
            if matches!(
                resource.mime_type.as_str(),
                "video/mp4" | "video/quicktime" | "video/mov"
            ) =>
        {
            let dir = TempDir::new(root).await?;
            let path = dir.write("source.mp4", &data).await?;
            let info = video_info(&path).await?;
            if info.has_audio && ffmpeg::resolve_ffmpeg().is_err() {
                return Err(video_error());
            }
            (data, info, resource.size * 2)
        }
        _ => return Err(AppError::bad_request("请选择支持的超分素材格式")),
    };
    if !(1..=4).contains(&scale)
        || base * scale * scale + (1 << 20) > crate::delivery::MAX_REMOTE_MEDIA_BYTES as i64
    {
        return Err(AppError::bad_request(
            "预计超分结果超过单个资源的大小限制，请降低倍率",
        ));
    }
    Ok((data, info))
}

async fn original_video(
    db: &Database,
    storage: &LocalResourceStore,
    row: &ResourceRow,
    dir: &TempDir,
    expected: &str,
) -> Option<PathBuf> {
    use tokio::io::AsyncReadExt;
    if row.kind != "video" || row.status != "ready" || !(1..=200 << 20).contains(&row.size) {
        return None;
    }
    let path = dir.0.join("source.mp4");
    let mut dest = fs::File::create_new(&path).await.ok()?;
    let mut hash = Sha256::new();
    let mut len = 0;
    if row.provider == "s3" {
        let cfg = r2::load_config(db.data_dir()).ok()?;
        let url = r2::bound_read_url(
            &cfg,
            &row.endpoint,
            &row.bucket,
            &row.object_key,
            &row.public_url,
        )
        .ok()?;
        let mut response = SafeHttpClient::from_env()
            .ok()?
            .for_origin(&url)
            .ok()?
            .send_json(Method::GET, &url, HeaderMap::new(), None)
            .await
            .ok()?;
        if response.status() != reqwest::StatusCode::OK {
            return None;
        }
        while let Some(chunk) = response.chunk().await.ok()? {
            len += chunk.len() as i64;
            if len > row.size {
                return None;
            }
            hash.update(&chunk);
            dest.write_all(&chunk).await.ok()?;
        }
    } else {
        storage
            .check_owned_object(&row.user_id, &row.object_key)
            .await
            .ok()?;
        let mut src = storage
            .open_verified(&row.object_key, row.size)
            .await
            .ok()?;
        let mut buf = vec![0; 64 << 10];
        loop {
            let n = src.read(&mut buf).await.ok()?;
            if n == 0 {
                break;
            }
            len += n as i64;
            if len > row.size {
                return None;
            }
            hash.update(&buf[..n]);
            dest.write_all(&buf[..n]).await.ok()?;
        }
    }
    dest.flush().await.ok()?;
    (len == row.size && format!("{:x}", hash.finalize()) == expected).then_some(path)
}

pub(crate) async fn finish_video_upscale(
    db: &Database,
    storage: &LocalResourceStore,
    task: &TaskRow,
    file: &mut beeftv_media::storage::StreamingWriter,
) -> Option<MediaMetadata> {
    use tokio::io::AsyncReadExt;
    let input: Value = serde_json::from_str(&task.input_json).ok()?;
    if input["mode"] != "video" {
        return None;
    }
    let options = &input["upscale"];
    let output = file.staged_path();
    let facts = video_info(output).await.ok()?;
    if facts.has_audio {
        return Some(facts);
    }
    let resource = repo::get_resource(db.pool(), &task.user_id, field(options, "resourceId"))
        .await
        .ok()??;
    let dir = TempDir::new(db.data_dir()).await.ok()?;
    let original = original_video(db, storage, &resource, &dir, field(options, "sha256")).await?;
    if !video_info(&original).await.ok()?.has_audio {
        return Some(facts);
    }
    let merged = dir.0.join("merged.mp4");
    let mut command = Command::new(ffmpeg::resolve_ffmpeg().ok()?);
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(["-nostdin", "-v", "error", "-n"]);
    for path in [output, original.as_path()] {
        command
            .args([
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                "mov,mp4,m4a,3gp,3g2,mj2",
                "-i",
            ])
            .arg(path);
    }
    command
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-t",
        ])
        .arg(format!("{:.3}", facts.duration_ms as f64 / 1000.0))
        .args(["-movflags", "+faststart"])
        .arg(&merged);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let status = tokio::time::timeout(Duration::from_secs(180), command.status())
        .await
        .ok()?
        .ok()?;
    if !status.success()
        || fs::metadata(&merged).await.ok()?.len() > crate::delivery::MAX_REMOTE_MEDIA_BYTES as u64
    {
        return None;
    }
    let info = video_info(&merged).await.ok()?;
    if !info.has_audio {
        return None;
    }
    let mut src = fs::File::open(merged).await.ok()?;
    file.restart().await.ok()?;
    let mut buf = vec![0; 64 << 10];
    loop {
        let n = src.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        file.write_chunk(&buf[..n]).await.ok()?;
    }
    Some(info)
}
