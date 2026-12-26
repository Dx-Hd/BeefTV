//! 受信任的资源读取与转码。外部描述不能指定路径、解码器、模型 URL 或命令参数。
use super::{references::Attachment, *};
use beeftv_db::{models::ResourceRow, repo};
use beeftv_media::{
    ffmpeg,
    probe::{self, MediaMetadata},
    storage::LocalResourceStore,
};
use beeftv_tasks::worker::transcription::{demuxer, feed};
use std::{
    io::Cursor,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{fs, io::AsyncWriteExt, process::Command};

const PART_LIMIT: usize = 8 << 20;
const INTERVAL_MS: i64 = 15_000;
static DECODER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

fn invalid() -> AppError {
    AppError::bad_request("素材无法安全读取或已变化，请重新选择已保存的文件")
}
fn decode_error() -> AppError {
    AppError::bad_request("媒体片段无法解码，请检查文件及 FFmpeg、FFprobe")
}

async fn owned(
    ops: &WorkspaceOps,
    store: &LocalResourceStore,
    item: &Attachment,
) -> Result<ResourceRow> {
    let row = repo::get_resource(ops.db().pool(), ops.workspace_id(), &item.resource_id)
        .await
        .map_err(AppError::internal)?
        .filter(|r| {
            r.status == "ready"
                && r.kind == item.kind
                && r.mime_type.starts_with(&format!("{}/", item.kind))
        })
        .ok_or_else(|| AppError::forbidden("素材类型或资源归属不匹配"))?;
    if !(1..=256 << 20).contains(&row.size) {
        return Err(invalid());
    }
    let key = &row.object_key;
    if key.contains([':', '\\']) || key.split('/').any(|s| matches!(s, ".." | "." | "")) {
        return Err(invalid());
    }
    let workspace = ops.workspace_id();
    let user_prefix = if key.starts_with(&format!("users/{workspace}/")) {
        format!("users/{workspace}")
    } else if key.starts_with(&format!("{workspace}/")) {
        workspace.to_owned()
    } else if row.provider == "s3" && key.starts_with(&format!("beeftv/resources/{workspace}/")) {
        format!("beeftv/resources/{workspace}")
    } else {
        return Err(invalid());
    };
    match row.provider.as_str() {
        "local" => {
            let file = store.resolve_path(&row.object_key).map_err(|_| invalid())?;
            let root = fs::canonicalize(store.root())
                .await
                .map_err(|_| invalid())?;
            let data = fs::canonicalize(ops.db().data_dir())
                .await
                .map_err(|_| invalid())?;
            if root != data.join("resources") {
                return Err(invalid());
            }
            let scoped = root.join(user_prefix);
            let actual = fs::canonicalize(&file).await.map_err(|_| invalid())?;
            if !scoped.starts_with(&root)
                || scoped == root
                || !actual.starts_with(&scoped)
                || !fs::symlink_metadata(&file)
                    .await
                    .map_err(|_| invalid())?
                    .is_file()
            {
                return Err(invalid());
            }
        }
        "s3" => {
            validate_message(&row.endpoint)?;
        }
        _ => return Err(invalid()),
    }
    let mut row = row;
    row.mime_type = row
        .mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    Ok(row)
}

fn checked_digest(row: &ResourceRow, hash: &str) -> Result<()> {
    let etag = row.etag.trim_matches('"');
    if etag.len() == 64
        && etag.bytes().all(|c| c.is_ascii_hexdigit())
        && !etag.eq_ignore_ascii_case(hash)
    {
        return Err(invalid());
    }
    Ok(())
}

fn decode_picture(
    input: impl std::io::BufRead + std::io::Seek,
    mime: &str,
) -> Result<(image::DynamicImage, &'static str)> {
    use image::ImageDecoder;
    let reader = image::ImageReader::new(input)
        .with_guessed_format()
        .map_err(|_| invalid())?;
    let fmt = reader.format().ok_or_else(invalid)?;
    if !matches!(
        fmt,
        image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP
    ) || (fmt.to_mime_type() != mime
        && !(fmt == image::ImageFormat::Jpeg && mime == "image/jpg"))
    {
        return Err(invalid());
    }
    let decoder = reader.into_decoder().map_err(|_| invalid())?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32 << 20 {
        return Err(invalid());
    }
    let src = image::DynamicImage::from_decoder(decoder).map_err(|_| invalid())?;
    Ok((src, fmt.to_mime_type()))
}

async fn picture(
    ops: &WorkspaceOps,
    store: &LocalResourceStore,
    row: &ResourceRow,
    prepared: &mut Prepared,
) -> Result<()> {
    let mime = row.mime_type.clone();
    if mime == "image/gif" {
        let source = Scratch::source(ops, store, row).await?;
        let frame = gif_preview(&source).await?;
        prepared.text("下图为 GIF 的首帧预览，只根据该帧判断静态画面。".into())?;
        return prepared.media("image/png", &frame);
    }
    if row.size <= 3 << 20 {
        let mut data = Vec::with_capacity(row.size as usize);
        let hash = feed(ops.db(), store, row, &mut data)
            .await
            .map_err(|_| invalid())?;
        checked_digest(row, &hash)?;
        let (bytes, mime) = tokio::task::spawn_blocking(move || {
            let (_, mime) = decode_picture(Cursor::new(&data), &mime)?;
            Ok::<_, AppError>((data, mime))
        })
        .await
        .map_err(AppError::internal)??;
        return prepared.media(mime, &bytes);
    }
    // 可能很大的原始文件仅在受限目录暂存，避免同时持有整份压缩文件和解码像素。
    let dir = Scratch::source(ops, store, row).await?;
    let bytes = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(dir.0.join("source")).map_err(|_| invalid())?;
        let (src, _) = decode_picture(std::io::BufReader::new(file), &mime)?;
        let mut preview = Vec::new();
        let reduced = src.thumbnail(src.width().min(1600), src.height().min(1600));
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut preview, 88)
            .encode_image(&reduced.to_rgb8())
            .map_err(|_| invalid())?;
        Ok::<_, AppError>(preview)
    })
    .await
    .map_err(AppError::internal)??;
    if bytes.len() > PART_LIMIT {
        return Err(invalid());
    }
    prepared.text("下图为压缩预览，只能据此判断可见的细节。".to_owned())?;
    prepared.media("image/jpeg", &bytes)
}

struct Scratch(PathBuf);
impl Scratch {
    async fn source(
        ops: &WorkspaceOps,
        store: &LocalResourceStore,
        row: &ResourceRow,
    ) -> Result<Self> {
        let path = ops
            .db()
            .data_dir()
            .join(format!(".assistant-media-{}", uuid::Uuid::new_v4()));
        let mut dir = fs::DirBuilder::new();
        dir.recursive(false);
        #[cfg(unix)]
        dir.mode(0o700);
        dir.create(&path).await.map_err(|_| invalid())?;
        let scratch = Self(path);
        let mut out = fs::File::create_new(scratch.0.join("source"))
            .await
            .map_err(|_| invalid())?;
        let digest = feed(ops.db(), store, row, &mut out)
            .await
            .map_err(|_| invalid())?;
        out.flush().await.map_err(|_| invalid())?;
        drop(out);
        checked_digest(row, &digest)?;
        Ok(scratch)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        for name in ["source", "clip.mp4", "samples.pcm"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn command(bin: &Path, format: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-v",
            "error",
            "-max_alloc",
            "67108864",
            "-protocol_whitelist",
            if format == "gif" { "pipe" } else { "file" },
            "-format_whitelist",
            format,
            "-f",
            format,
        ]);
    if format == "mov" {
        cmd.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd
}

async fn gif_preview(dir: &Scratch) -> Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut source = fs::File::open(dir.0.join("source"))
        .await
        .map_err(|_| invalid())?;
    let mut header = [0u8; 10];
    source
        .read_exact(&mut header)
        .await
        .map_err(|_| invalid())?;
    let width = u16::from_le_bytes([header[6], header[7]]);
    let height = u16::from_le_bytes([header[8], header[9]]);
    if !matches!(&header[..6], b"GIF87a" | b"GIF89a")
        || !(1..=32 << 20).contains(&(u32::from(width) * u32::from(height)))
    {
        return Err(invalid());
    }
    source.rewind().await.map_err(|_| invalid())?;
    // 输入只从已核验的文件句柄读取，解码器不接收储存地址或用户路径。
    let mut cmd = command(
        &ffmpeg::resolve_ffmpeg().map_err(|_| decode_error())?,
        "gif",
    );
    cmd.stdin(Stdio::from(source.into_std().await)).args([
        "-nostdin",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-i",
        "pipe:0",
        "-map",
        "0:v:0",
        "-map_metadata",
        "-1",
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-vf",
        "scale=w='min(1400,iw)':h='min(1400,ih)':force_original_aspect_ratio=decrease",
        "-threads",
        "1",
        "-c:v",
        "png",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    let result = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| decode_error())?
        .map_err(|_| decode_error())?;
    if !result.status.success()
        || result.stdout.len() > PART_LIMIT
        || image::guess_format(&result.stdout).ok() != Some(image::ImageFormat::Png)
    {
        return Err(decode_error());
    }
    Ok(result.stdout)
}

async fn facts(dir: &Scratch, format: &str) -> Result<MediaMetadata> {
    let mut cmd = command(
        &ffmpeg::resolve_ffprobe().map_err(|_| decode_error())?,
        format,
    );
    cmd.args(["-show_entries","stream=codec_type,codec_name,width,height,avg_frame_rate,duration:format=duration,format_name","-of","json"])
        .arg(dir.0.join("source"));
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| decode_error())?
        .map_err(|_| decode_error())?;
    if !out.status.success() {
        return Err(decode_error());
    }
    probe::parse_probe_json(&out.stdout).map_err(|_| decode_error())
}

pub(super) fn wav(pcm: Vec<u8>, rate: u32) -> Result<Vec<u8>> {
    if pcm.is_empty() || pcm.len() > 24_000 * 2 * 16 || !pcm.len().is_multiple_of(2) {
        return Err(decode_error());
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(2 * rate).to_le_bytes());
    out.extend_from_slice(b"\x02\0\x10\0data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(&pcm);
    Ok(out)
}

async fn clip(dir: &Scratch, format: &str, video: bool, start: i64, end: i64) -> Result<Vec<u8>> {
    let mut cmd = command(
        &ffmpeg::resolve_ffmpeg().map_err(|_| decode_error())?,
        format,
    );
    cmd.args(["-nostdin", "-threads", "2", "-filter_threads", "1", "-ss"])
        .arg(format!("{:.3}", start as f64 / 1000.))
        .arg("-i")
        .arg(dir.0.join("source"))
        .arg("-t")
        .arg(format!("{:.3}", (end - start) as f64 / 1000.))
        .args([
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-fs",
        ])
        .arg((PART_LIMIT + 1).to_string());
    let file = if video {
        cmd.args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-vf",
            "scale=w='min(640,iw)':h=-2:force_divisible_by=2:force_original_aspect_ratio=decrease",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "2",
            "-preset",
            "veryfast",
            "-crf",
            "27",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]);
        dir.0.join("clip.mp4")
    } else {
        cmd.args([
            "-map",
            "0:a:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "24000",
            "-c:a",
            "pcm_s16le",
            "-f",
            "s16le",
        ]);
        dir.0.join("samples.pcm")
    };
    cmd.arg("-y").arg(&file).stdout(Stdio::null());
    let status = tokio::time::timeout(Duration::from_secs(45), cmd.status())
        .await
        .map_err(|_| decode_error())?
        .map_err(|_| decode_error())?;
    if !status.success()
        || !(1..=PART_LIMIT as u64)
            .contains(&fs::metadata(&file).await.map_err(|_| decode_error())?.len())
    {
        return Err(decode_error());
    }
    if video {
        let result = probe::probe_video(&file)
            .await
            .map_err(|_| decode_error())?;
        if !result.has_video || result.duration_ms < 1 {
            return Err(decode_error());
        }
    }
    let bytes = fs::read(file).await.map_err(|_| decode_error())?;
    if video { Ok(bytes) } else { wav(bytes, 24_000) }
}

pub(super) async fn add(
    ops: &WorkspaceOps,
    prepared: &mut Prepared,
    mut item: Attachment,
    explicit: bool,
) -> Result<()> {
    let store = LocalResourceStore::from_data_dir(ops.db().data_dir());
    let row = owned(ops, &store, &item).await?;
    let _slot = DECODER.acquire().await.map_err(|_| invalid())?;
    if item.name.len() > 512 || item.name.chars().any(char::is_control) {
        return Err(invalid());
    }
    validate_message(&item.name)?;
    if item.name.is_empty() {
        item.name = "未命名素材".into()
    }
    item.bytes = row.size as u64;
    item.mime_type = row.mime_type.clone();
    item.duration_ms = None;
    let av = if item.kind == "image" {
        None
    } else {
        let format = demuxer(&row.mime_type).map_err(|_| decode_error())?;
        let dir = Scratch::source(ops, &store, &row).await?;
        let info = facts(&dir, format).await?;
        let video = item.kind == "video";
        if info.duration_ms <= 0
            || (video && (!info.has_video || info.width < 1 || info.height < 1))
            || (!video && !info.has_audio)
        {
            return Err(decode_error());
        }
        item.duration_ms = Some(info.duration_ms);
        let start = (item.start.unwrap_or_default() * 1000.).round() as i64;
        let end = item
            .end
            .map(|v| (v * 1000.).round() as i64)
            .unwrap_or(info.duration_ms);
        if end <= start || start >= info.duration_ms || end > info.duration_ms.saturating_add(50) {
            return Err(AppError::bad_request("请在素材实际时长内选择有效片段"));
        }
        if end - start > 32 * INTERVAL_MS {
            return Err(AppError::bad_request("素材过长，请选择较短的音视频区间"));
        }
        Some((dir, format, video, start, end.min(info.duration_ms)))
    };
    let descriptor = serde_json::to_value(&item).map_err(AppError::internal)?;
    prepared.text(format!("用户提供素材 @{}：{descriptor}", item.name))?;
    if explicit {
        prepared.attachments.push(descriptor)
    }
    if let Some((dir, format, video, mut start, end)) = av {
        while start < end {
            let until = (start + INTERVAL_MS).min(end);
            let bytes = clip(&dir, format, video, start, until).await?;
            prepared.text(format!("原文件区间 {start} 至 {until} 毫秒"))?;
            prepared.media(if video { "video/mp4" } else { "audio/wav" }, &bytes)?;
            start = until;
        }
        Ok(())
    } else {
        picture(ops, &store, &row, prepared).await
    }
}
