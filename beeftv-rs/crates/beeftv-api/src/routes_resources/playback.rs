//! 原片在 resources 中，浏览器播放副本仅允许写到 playback/<资源 ID>.mp4。
//! 对象发布、缓存清理和删除共享短锁。FFmpeg 在锁外执行，使用全进程共享转码名额。
use super::{
    ApiError, ApiResult, AppError, AppState, Path, ResourceRow, State, Value, json, ok, repo,
};
use beeftv_media::ffmpeg;
use std::{
    collections::HashSet,
    io::ErrorKind,
    path::PathBuf,
    sync::{LazyLock, Mutex as StdMutex},
};
use tokio::{fs, sync::Mutex};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ApiError>;
pub(super) static CACHE: Mutex<()> = Mutex::const_new(());
static RUNNING: LazyLock<StdMutex<HashSet<PathBuf>>> = LazyLock::new(StdMutex::default);
struct Running(PathBuf);
impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut active) = RUNNING.lock() {
            active.remove(&self.0);
        }
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn invalid() -> AppError {
    AppError::conflict("播放副本记录或目录异常，已停止访问")
}
fn key(id: &str) -> Result<String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(invalid().into());
    }
    Ok(format!("{id}.mp4"))
}

async fn location(s: &AppState, r: &ResourceRow, create: bool) -> Result<PathBuf> {
    let expected = key(&r.id)?;
    if !r.playback_object_key.is_empty() && r.playback_object_key != expected {
        return Err(invalid().into());
    }
    let root = s.db.data_dir().join("playback");
    if create
        && let Err(err) = fs::create_dir(&root).await
        && err.kind() != ErrorKind::AlreadyExists
    {
        return Err(AppError::internal(err).into());
    }
    let path = root.join(expected);
    match fs::symlink_metadata(&root).await {
        Ok(meta) if meta.file_type().is_dir() => {}
        Err(e) if e.kind() == ErrorKind::NotFound && !create => return Ok(path),
        _ => return Err(invalid().into()),
    }
    let parent = fs::canonicalize(s.db.data_dir())
        .await
        .map_err(AppError::internal)?;
    if fs::canonicalize(&root).await.map_err(AppError::internal)? != parent.join("playback") {
        return Err(invalid().into());
    }
    match fs::symlink_metadata(&path).await {
        Ok(meta) if meta.file_type().is_file() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        _ => return Err(invalid().into()),
    }
    Ok(path)
}

async fn original(s: &AppState, row: &ResourceRow) -> Result<PathBuf> {
    beeftv_tasks::delivery::check_local_source(&s.db, &s.storage, row).await?;
    let path = s
        .storage
        .resolve_path(&row.object_key)
        .map_err(|_| invalid())?;
    let canonical = fs::canonicalize(&path).await.map_err(|e| match e.kind() {
        ErrorKind::NotFound => AppError::not_found("视频原文件缺失"),
        _ => AppError::internal(e),
    })?;
    let root = fs::canonicalize(s.storage.root())
        .await
        .map_err(AppError::internal)?;
    if !canonical.starts_with(root)
        || !fs::symlink_metadata(&path)
            .await
            .map_err(AppError::internal)?
            .file_type()
            .is_file()
    {
        return Err(invalid().into());
    }
    Ok(path)
}

async fn ready_file(s: &AppState, row: &ResourceRow) -> Result<Option<(fs::File, u64)>> {
    if row.status != "ready"
        || row.provider != "local"
        || row.kind != "video"
        || row.playback_status != "ready"
        || row.playback_object_key.is_empty()
    {
        return Ok(None);
    }
    let file = match fs::File::open(location(s, row, false).await?).await {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(AppError::internal(e).into()),
    };
    let n = file.metadata().await.map_err(AppError::internal)?.len();
    Ok((n > 0).then_some((file, n)))
}

pub(super) async fn open(s: &AppState, row: &ResourceRow) -> Result<Option<(fs::File, u64)>> {
    let _cache = CACHE.lock().await;
    ready_file(s, row).await
}

pub(super) async fn discard(s: &AppState, row: &ResourceRow) -> Result<()> {
    if row.playback_object_key.is_empty() {
        return Ok(());
    }
    let path = location(s, row, false).await?;
    match fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::internal(e).into()),
    }
}

pub(super) async fn clear(State(s): State<AppState>) -> ApiResult<Value> {
    let _cache = CACHE.lock().await;
    let mut count = 0;
    for row in repo::playback_copies(s.db.pool(), &s.workspace_id).await? {
        discard(&s, &row).await?;
        repo::update_playback(s.db.pool(), &row, "none", "", "").await?;
        count += 1;
    }
    Ok(ok(json!({"cleared":count})))
}

async fn run(s: AppState, row: ResourceRow, source: PathBuf, job: Running) -> Result<()> {
    let _slot = ffmpeg::transcode_permit().await;
    let temporary = Temp(
        job.0
            .with_file_name(format!(".{}-{}.tmp.mp4", row.id, Uuid::new_v4())),
    );
    let result = ffmpeg::transcode_playback(&source, &temporary.0).await;
    drop(_slot);
    let _cache = CACHE.lock().await;
    let Some(current) = repo::get_resource(s.db.pool(), &row.user_id, &row.id).await? else {
        return Ok(());
    };
    if current.playback_status != "processing" || current.object_key != row.object_key {
        return Ok(());
    }
    if result.is_err()
        || location(&s, &row, true).await? != job.0
        || fs::rename(&temporary.0, &job.0).await.is_err()
    {
        repo::update_playback(
            s.db.pool(),
            &row,
            "failed",
            "",
            "未能转换视频，请检查原片和媒体工具后重试",
        )
        .await?;
    } else if let Err(e) =
        repo::update_playback(s.db.pool(), &row, "ready", &key(&row.id)?, "").await
    {
        let _ = fs::remove_file(&job.0).await;
        return Err(e.into());
    }
    Ok(())
}

pub(crate) async fn begin(s: &AppState, id: &str, recovery: bool) -> Result<ResourceRow> {
    let _cache = CACHE.lock().await;
    let row = repo::get_resource(s.db.pool(), &s.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;
    if recovery && row.playback_status != "processing" {
        return Ok(row);
    }
    if row.provider != "local" || row.status != "ready" || row.kind != "video" {
        return Err(AppError::bad_request("仅支持为已就绪的本地视频准备兼容播放副本").into());
    }
    if ready_file(s, &row).await?.is_some() {
        return Ok(row);
    }
    let target = location(s, &row, true).await?;
    if !RUNNING
        .lock()
        .map_err(|_| invalid())?
        .insert(target.clone())
    {
        return Ok(row);
    }
    let active = Running(target);
    let source = match original(s, &row).await {
        Ok(p) => p,
        Err(e) => {
            let failed =
                repo::update_playback(s.db.pool(), &row, "failed", "", "视频原文件无法读取")
                    .await?;
            if recovery {
                return Ok(failed);
            }
            return Err(e);
        }
    };
    if ffmpeg::resolve_ffmpeg().is_err() || ffmpeg::resolve_ffprobe().is_err() {
        let failed =
            repo::update_playback(s.db.pool(), &row, "failed", "", "服务端未安装视频处理工具")
                .await?;
        if recovery {
            return Ok(failed);
        }
        return Err(AppError::new(503, "服务端未安装视频处理工具").into());
    }
    let processing = repo::update_playback(s.db.pool(), &row, "processing", "", "").await?;
    let state = s.clone();
    let claimed = processing.clone();
    tokio::spawn(async move {
        if run(state, claimed, source, active).await.is_err() {
            tracing::warn!("播放副本发布中断，重新读取资源时将恢复");
        }
    });
    Ok(processing)
}

pub(super) async fn prepare(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let row = begin(&s, &id, false).await?;
    Ok(ok(json!({"resource":row})))
}

pub(super) async fn automatic(s: &AppState, row: ResourceRow) -> Result<ResourceRow> {
    match begin(s, &row.id, false).await {
        Ok(updated) => Ok(updated),
        Err(_) => repo::get_resource(s.db.pool(), &s.workspace_id, &row.id)
            .await?
            .ok_or_else(|| AppError::not_found("资源不存在").into()),
    }
}

pub(crate) async fn recover(s: &AppState, row: ResourceRow) -> Result<ResourceRow> {
    if row.playback_status == "processing" && row.kind == "video" && row.provider == "local" {
        return begin(s, &row.id, true).await;
    }
    Ok(row)
}
