//! Private derived images. Publishing a preview never changes the resource
//! row or the status of the upload/generation that created it.
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::{Database, models::ResourceRow, repo};
use beeftv_media::{ffmpeg, probe::VIDEO_CONTAINERS, storage::LocalResourceStore};
use image::{ImageDecoder, ImageReader, Limits};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{fs, process::Command, sync::Mutex};
use uuid::Uuid;

const EDGE: u32 = 512;
const MAX_BYTES: u64 = 512 * 1024;
static LOCKS: [Mutex<()>; 256] = [const { Mutex::const_new(()) }; 256];

pub struct Preview {
    pub bytes: Vec<u8>,
    pub etag: String,
}

fn identity(row: &ResourceRow) -> String {
    sha256_hex(&format!("{}\0{}", row.user_id, row.id))
}

fn lock(id: &str) -> &'static Mutex<()> {
    &LOCKS[usize::from_str_radix(&id[..2], 16).expect("hex digest")]
}

fn unavailable() -> AppError {
    AppError::new(503, "暂时无法生成预览，原文件不受影响")
}

fn compatible(row: &ResourceRow) -> bool {
    row.status == "ready"
        && matches!(row.kind.as_str(), "image" | "video")
        && matches!(row.provider.as_str(), "" | "local")
        && !row.id.is_empty()
        && !row.user_id.is_empty()
        && row.size > 0
}

async fn directory(root: &Path, id: &str, create: bool) -> Option<PathBuf> {
    let base = fs::canonicalize(root).await.ok()?;
    let mut dir = base;
    for part in ["thumbnails", id] {
        dir.push(part);
        if create
            && let Err(e) = fs::create_dir(&dir).await
            && e.kind() != ErrorKind::AlreadyExists
        {
            return None;
        }
        if !fs::symlink_metadata(&dir).await.ok()?.is_dir()
            || fs::canonicalize(&dir).await.ok()? != dir
        {
            return None;
        }
    }
    Some(dir)
}

async fn prune(dir: &Path, keep: Option<&Path>) {
    let Ok(mut items) = fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(item)) = items.next_entry().await {
        if Some(item.path().as_path()) == keep || !item.file_type().await.is_ok_and(|f| f.is_file())
        {
            continue;
        }
        let name = item.file_name();
        let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".jpg")) else {
            continue;
        };
        if (stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
            || stem
                .strip_prefix(".tmp-")
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        {
            let _ = fs::remove_file(item.path()).await;
        }
    }
}

pub async fn discard(db: &Database, row: &ResourceRow) {
    let id = identity(row);
    let _lock = lock(&id).lock().await;
    if let Some(dir) = directory(db.data_dir(), &id, false).await {
        prune(&dir, None).await;
        let _ = fs::remove_dir(dir).await;
    }
}

async fn version(db: &Database, store: &LocalResourceStore, row: &ResourceRow) -> Option<String> {
    super::check_local_source(db, store, row).await.ok()?;
    let file = store.open_verified(&row.object_key, row.size).await.ok()?;
    let m = file.metadata().await.ok()?;
    let source = format!(
        "preview-v1\0{}\0{}\0{}\0{}\0{:?}\0{:?}",
        row.kind,
        row.object_key,
        row.size,
        row.etag,
        m.modified().ok()?,
        m.created().ok()
    );
    Some(sha256_hex(&source))
}

fn image_preview(input: &Path) -> Option<Vec<u8>> {
    let mut reader = ImageReader::open(input).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(160 << 20);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    if decoder.total_bytes() > 160 << 20 {
        return None;
    }
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let small = if image.width() > EDGE || image.height() > EDGE {
        image.thumbnail(EDGE, EDGE)
    } else {
        image
    };
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 76)
        .encode_image(&small.to_rgb8())
        .ok()?;
    Some(bytes)
}

async fn cover(input: &Path, path: &Path) -> Option<()> {
    let mut cmd = Command::new(ffmpeg::resolve_ffmpeg().ok()?);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-n",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            VIDEO_CONTAINERS,
            "-max_alloc",
            "134217728",
            "-i",
        ])
        .arg(input)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-frames:v",
            "1",
            "-vf",
            &format!(
                "scale=w='min({EDGE},iw)':h='min({EDGE},ih)':force_original_aspect_ratio=decrease"
            ),
            "-threads",
            "1",
            "-c:v",
            "mjpeg",
            "-q:v",
            "6",
            "-f",
            "image2",
            "-update",
            "1",
        ])
        .arg(path);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    tokio::time::timeout(Duration::from_secs(25), cmd.status())
        .await
        .ok()?
        .ok()?
        .success()
        .then_some(())
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn bytes(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).await.ok()?;
    if !meta.is_file() || !(4..=MAX_BYTES).contains(&meta.len()) {
        return None;
    }
    let data = fs::read(path).await.ok()?;
    (data.starts_with(&[0xff, 0xd8]) && data.ends_with(&[0xff, 0xd9])).then_some(data)
}

async fn render(store: &LocalResourceStore, row: &ResourceRow, tmp: &Path) -> Option<Vec<u8>> {
    let source = store.resolve_path(&row.object_key).ok()?;
    if row.kind == "video" {
        cover(&source, tmp).await?;
    } else {
        let data = tokio::task::spawn_blocking(move || image_preview(&source))
            .await
            .ok()??;
        if data.len() > MAX_BYTES as usize {
            return None;
        }
        fs::write(tmp, data).await.ok()?;
    }
    bytes(tmp).await
}

pub async fn get(
    db: &Database,
    store: &LocalResourceStore,
    row: &ResourceRow,
) -> Result<Preview, AppError> {
    if !compatible(row) {
        return Err(AppError::not_found("该资源没有可用的本地预览"));
    }
    let id = identity(row);
    let _lock = lock(&id).lock().await;
    let stamp = version(db, store, row)
        .await
        .ok_or_else(|| AppError::not_found("资源原文件不可用"))?;
    let dir = directory(db.data_dir(), &id, true)
        .await
        .ok_or_else(unavailable)?;
    let path = dir.join(format!("{stamp}.jpg"));
    let etag = format!("\"preview-{stamp}\"");
    if let Some(bytes) = bytes(&path).await {
        return Ok(Preview { bytes, etag });
    }
    drop(_lock);
    let _slot = ffmpeg::transcode_permit().await;
    let _lock = lock(&id).lock().await;
    if version(db, store, row).await.as_deref() != Some(stamp.as_str())
        || directory(db.data_dir(), &id, false).await.as_deref() != Some(dir.as_path())
    {
        return Err(AppError::conflict("原资源已变化，请重新加载"));
    }
    if let Some(bytes) = bytes(&path).await {
        return Ok(Preview { bytes, etag });
    }
    let tmp = Temp(dir.join(format!(".tmp-{}.jpg", Uuid::new_v4())));
    let bytes = render(store, row, &tmp.0).await.ok_or_else(unavailable)?;
    drop(_slot);
    let current = repo::get_resource(db.pool(), &row.user_id, &row.id)
        .await
        .map_err(AppError::internal)?
        .filter(compatible)
        .ok_or_else(|| AppError::not_found("原资源已删除"))?;
    if version(db, store, &current).await.as_deref() != Some(stamp.as_str()) {
        return Err(AppError::conflict("资源版本已变化，请重新加载"));
    }
    fs::rename(&tmp.0, &path).await.map_err(|_| unavailable())?;
    prune(&dir, Some(&path)).await;
    Ok(Preview { bytes, etag })
}

pub fn schedule(db: &Database, store: &LocalResourceStore, row: &ResourceRow) {
    if !compatible(row) {
        return;
    }
    let (db, store, row) = (db.clone(), store.clone(), row.clone());
    tokio::spawn(async move {
        if !db.pool().is_closed() {
            let _ = get(&db, &store, &row).await;
        }
    });
}
