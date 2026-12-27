//! 分片写入临时文件后原子发布，校验通过的分片和最终资源回执跨进程重启保留。
use crate::{
    ApiError, ApiResult, AppState, ok,
    routes_resources::{Upload, upload},
};
use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    http::HeaderMap,
    routing::{delete, post, put},
};
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::repo::{self, UploadSession};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path as FsPath, PathBuf},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};
use uuid::Uuid;

const CHUNK: i64 = 8 << 20;
type Result<T> = std::result::Result<T, ApiError>;
type Parts = BTreeMap<i64, String>;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    file_name: String,
    #[serde(default)]
    kind: String,
    size: i64,
    #[serde(default)]
    width: i64,
    #[serde(default)]
    height: i64,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default, skip_serializing)]
    idempotency_key: String,
}
impl Start {
    fn count(&self) -> i64 {
        (self.size - 1) / CHUNK + 1
    }
    fn length(&self, i: i64) -> Result<usize> {
        if !(0..self.count()).contains(&i) {
            return Err(AppError::bad_request("无效的分片序号").into());
        }
        Ok((self.size - i * CHUNK).min(CHUNK) as usize)
    }
    fn validate(&self) -> Result<()> {
        if self.file_name.is_empty()
            || self.file_name.len() > 255
            || self.file_name.chars().any(char::is_control)
        {
            return Err(AppError::bad_request("文件名不能为空且不能超过 255 字节").into());
        }
        if self.size < 1 || self.width < 0 || self.height < 0 || self.duration_ms < 0 {
            return Err(AppError::bad_request("上传文件大小、尺寸或时长无效").into());
        }
        Ok(())
    }
}

fn unsafe_path() -> AppError {
    AppError::conflict("分片目录或文件异常，已停止处理")
}
fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id)
}

async fn directory(s: &AppState, id: &str, create: bool) -> Result<PathBuf> {
    if !valid_id(id) {
        return Err(unsafe_path().into());
    }
    let root = s.storage.root().join(".uploads");
    let dir = root.join(id);
    if create {
        fs::create_dir_all(s.storage.root())
            .await
            .map_err(AppError::internal)?;
    }
    for path in [&root, &dir] {
        if create
            && let Err(e) = fs::create_dir(path).await
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(AppError::internal(e).into());
        }
        match fs::symlink_metadata(path).await {
            Ok(meta) if meta.file_type().is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound && !create => return Ok(dir.clone()),
            _ => return Err(unsafe_path().into()),
        }
    }
    Ok(dir)
}

async fn cleanup(s: &AppState, id: &str) -> Result<()> {
    let dir = directory(s, id, false).await?;
    let mut items = match fs::read_dir(&dir).await {
        Ok(items) => items,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(AppError::internal(e).into()),
    };
    while let Some(entry) = items.next_entry().await.map_err(AppError::internal)? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("chunk-") && name.ends_with(".part")
            || name.starts_with(".chunk-") && name.ends_with(".tmp"))
            || !entry
                .file_type()
                .await
                .map_err(AppError::internal)?
                .is_file()
        {
            return Err(unsafe_path().into());
        }
        fs::remove_file(entry.path())
            .await
            .map_err(AppError::internal)?;
    }
    drop(items);
    fs::remove_dir(dir).await.map_err(AppError::internal)?;
    Ok(())
}

fn unpack(row: &UploadSession) -> Result<(Start, Parts)> {
    let request: Start = serde_json::from_str(&row.request_json).map_err(|_| unsafe_path())?;
    request.validate()?;
    let parts: Parts = serde_json::from_str(&row.parts_json).map_err(|_| unsafe_path())?;
    Ok((request, parts))
}

fn part(dir: &FsPath, index: i64) -> PathBuf {
    dir.join(format!("chunk-{index}.part"))
}
async fn verified(
    dir: &FsPath,
    index: i64,
    size: usize,
    parts: &Parts,
    mut destination: Option<&mut beeftv_media::storage::StreamingWriter>,
) -> Result<bool> {
    let Some(expected) = parts.get(&index) else {
        return Ok(false);
    };
    let path = part(dir, index);
    match fs::symlink_metadata(&path).await {
        Ok(meta) if !meta.is_file() => return Err(unsafe_path().into()),
        Ok(meta) if meta.len() != size as u64 => return Ok(false),
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(AppError::internal(e).into()),
    }
    let mut file = fs::File::open(&path).await.map_err(AppError::internal)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 << 10];
    let mut count = 0;
    loop {
        let n = file.read(&mut buf).await.map_err(AppError::internal)?;
        if n == 0 {
            break;
        }
        count += n;
        if count > size {
            return Ok(false);
        }
        hash.update(&buf[..n]);
        if let Some(ref mut writer) = destination {
            writer
                .write_chunk(&buf[..n])
                .await
                .map_err(AppError::internal)?;
        }
    }
    Ok(count == size && &hex::encode(hash.finalize()) == expected)
}

struct Fragment(PathBuf);
impl Drop for Fragment {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn refresh(
    s: &AppState,
    id: &str,
) -> Result<(tokio::sync::MutexGuard<'static, ()>, UploadSession)> {
    if !valid_id(id) {
        return Err(AppError::bad_request("无效的上传会话 ID").into());
    }
    let row = repo::upload_session(s.db.pool(), &s.workspace_id, id).await?;
    let guard = upload::lock(s, &row.upload_key).await;
    let row = repo::upload_session(s.db.pool(), &s.workspace_id, id).await?;
    Ok((guard, row))
}

pub(crate) async fn expire(s: &AppState) -> Result<()> {
    for expired in repo::expire_uploads(s.db.pool(), &s.workspace_id).await? {
        if cleanup(s, &expired).await.is_err() {
            tracing::warn!("有过期分片文件未能清理");
        }
    }
    Ok(())
}

async fn start(
    State(s): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> ApiResult<Value> {
    let raw = to_bytes(request.into_body(), 16 << 10)
        .await
        .map_err(|_| AppError::new(413, "分片上传请求过大"))?;
    let mut req: Start =
        serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("分片上传参数无效"))?;
    req.file_name = req.file_name.trim().to_owned();
    req.kind = upload::kind(&req.kind);
    req.validate()?;
    let id = Uuid::new_v4().to_string();
    let key = upload::identity(&headers, &req.idempotency_key)?.unwrap_or_else(|| sha256_hex(&id));
    let _guard = upload::lock(&s, &key).await;
    let pool = s.db.pool();
    let user = &s.workspace_id;
    expire(&s).await?;
    let mut completed = None;
    if let Some(r) = repo::resource_by_upload_key(pool, user, &key).await? {
        if r.size != req.size || r.kind != req.kind {
            return Err(upload::conflict().into());
        }
        // 旧后端只保留资源行。存在本服务的分片回执时使用原始请求参数，避免把探测出的实际尺寸误认成不同请求。
        if (r.width, r.height, r.duration_ms) != (req.width, req.height, req.duration_ms)
            && repo::session_for_key(pool, user, &key).await?.is_none()
        {
            return Err(upload::conflict().into());
        }
        if upload::present(&s, &r).await? {
            completed = Some(r.id);
        }
    }
    let meta = UploadSession {
        id,
        upload_key: key,
        request_json: serde_json::to_string(&req).map_err(AppError::internal)?,
        parts_json: "{}".into(),
        resource_id: completed,
    };
    let row = repo::begin_upload_session(pool, user, &meta, s.security.require_auth)
        .await?
        .ok_or_else(|| AppError::new(429, "同时进行的上传过多，请稍后重试"))?;
    let count = req.count();
    let mut received = Vec::new();
    if row.resource_id.is_some() {
        received.extend(0..count);
        if cleanup(&s, &row.id).await.is_err() {
            tracing::warn!("已完成上传的分片未能清理");
        }
    } else {
        let (_, parts) = unpack(&row)?;
        let dir = match directory(&s, &row.id, true).await {
            Ok(dir) => dir,
            Err(err) => {
                if row.id == meta.id {
                    repo::cancel_upload_session(pool, user, &row.id).await?;
                }
                return Err(err);
            }
        };
        for &i in parts.keys() {
            if verified(&dir, i, req.length(i)?, &parts, None).await? {
                received.push(i);
            }
        }
    }
    Ok(ok(
        json!({"uploadId":row.id,"chunkSize":CHUNK,"chunkCount":count,"received":received}),
    ))
}

async fn put_chunk(
    State(s): State<AppState>,
    Path((id, index)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Value> {
    let index = index
        .parse::<i64>()
        .map_err(|_| AppError::bad_request("分片序号无效"))?;
    // Bound temporary files, not the overall upload duration. Do not hold a
    // session lock while waiting for a slow client or block cancellation.
    static INGRESS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let _slot = INGRESS.acquire().await.map_err(AppError::internal)?;
    let (size, mut staged) = {
        let (_guard, row) = refresh(&s, &id).await?;
        let (meta, _) = unpack(&row)?;
        let size = meta.length(index)?;
        let temp = if row.resource_id.is_none() {
            let path = directory(&s, &id, true)
                .await?
                .join(format!(".chunk-{index}-{}.tmp", Uuid::new_v4()));
            let file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .await
                .map_err(AppError::internal)?;
            Some((file, Fragment(path)))
        } else {
            None
        };
        (size, temp)
    };
    let mut data = request.into_body().into_data_stream();
    let mut count = 0;
    let mut hash = Sha256::new();
    while let Some(chunk) = tokio::time::timeout(std::time::Duration::from_secs(120), data.next())
        .await
        .map_err(|_| AppError::new(408, "本分片长时间未收到数据，请继续上传"))?
    {
        let chunk = chunk.map_err(|_| AppError::bad_request("上传分片中断，请继续上传"))?;
        count += chunk.len();
        if count > CHUNK as usize {
            return Err(AppError::new(413, "上传分片过大").into());
        }
        if count > size {
            return Err(AppError::bad_request("分片字节数与声明不一致").into());
        }
        hash.update(&chunk);
        if let Some((file, _)) = &mut staged {
            file.write_all(&chunk).await.map_err(AppError::internal)?;
        }
    }
    if count != size {
        return Err(AppError::bad_request("分片字节数与声明不一致").into());
    }
    let checksum = hex::encode(hash.finalize());
    let (_guard, row) = refresh(&s, &id).await?;
    let (meta, mut parts) = unpack(&row)?;
    if size != meta.length(index)? {
        return Err(upload::conflict().into());
    }
    let answer = ok(json!({"index":index}));
    if row.resource_id.is_some() {
        if parts.get(&index) != Some(&checksum) {
            return Err(upload::conflict().into());
        }
        return Ok(answer);
    }
    let dir = directory(&s, &id, false).await?;
    if verified(&dir, index, size, &parts, None).await? {
        if parts.get(&index) != Some(&checksum) {
            return Err(upload::conflict().into());
        }
    } else {
        let (file, tmp) = staged.ok_or_else(unsafe_path)?;
        file.sync_all().await.map_err(AppError::internal)?;
        drop(file);
        if !fs::symlink_metadata(&tmp.0)
            .await
            .is_ok_and(|m| m.is_file() && m.len() == size as u64)
        {
            return Err(unsafe_path().into());
        }
        fs::rename(&tmp.0, part(&dir, index))
            .await
            .map_err(AppError::internal)?;
        parts.insert(index, checksum);
    }
    let parts = serde_json::to_string(&parts).map_err(AppError::internal)?;
    repo::save_upload_parts(s.db.pool(), &s.workspace_id, &id, &parts).await?;
    Ok(answer)
}

async fn finish(s: &AppState, id: &str) -> ApiResult<Value> {
    let (_guard, row) = refresh(s, id).await?;
    if let Some(rid) = row.resource_id {
        let r = repo::get_resource(s.db.pool(), &s.workspace_id, &rid)
            .await?
            .ok_or_else(|| AppError::not_found("上传资源不存在"))?;
        if !upload::present(s, &r).await? {
            return Err(AppError::conflict("上传文件已丢失，请重新续传").into());
        }
        if cleanup(s, id).await.is_err() {
            tracing::warn!("已完成上传的分片未能清理");
        }
        return Ok(ok(json!({"resource":r})));
    }
    let (meta, parts) = unpack(&row)?;
    let dir = directory(s, id, false).await?;
    let object_id = Uuid::new_v4().to_string();
    let mut writer = s
        .storage
        .begin_stream_write(&s.workspace_id, &object_id, Some(&meta.file_name), None)
        .await
        .map_err(AppError::internal)?;
    for i in 0..meta.count() {
        if !verified(&dir, i, meta.length(i)?, &parts, Some(&mut writer)).await? {
            return Err(AppError::bad_request(format!("分片 {i} 缺失或损坏，请续传")).into());
        }
    }
    let mut stored = writer.finish().await.map_err(AppError::internal)?;
    stored.kind = meta.kind;
    let upload = Upload {
        stored,
        width: meta.width,
        height: meta.height,
        duration_ms: meta.duration_ms,
    };
    let result = upload::commit(
        s,
        upload,
        &object_id,
        Some(&row.upload_key),
        repo::UploadSource::Session(id),
    )
    .await?;
    if cleanup(s, id).await.is_err() {
        tracing::warn!("已完成上传的分片未能清理");
    }
    Ok(ok(json!({"resource":result})))
}

async fn complete(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    tokio::spawn(async move { finish(&s, &id).await })
        .await
        .map_err(AppError::internal)?
}
async fn cancel(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let (_guard, row) = refresh(&s, &id).await?;
    if row.resource_id.is_some() {
        return Err(AppError::conflict("上传已完成，不能取消").into());
    }
    cleanup(&s, &id).await?;
    repo::cancel_upload_session(s.db.pool(), &s.workspace_id, &id).await?;
    Ok(ok(json!({"cancelled":true})))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/resources/uploads", post(start))
        .route("/resources/uploads/{id}", delete(cancel))
        .route("/resources/uploads/{id}/chunks/{index}", put(put_chunk))
        .route("/resources/uploads/{id}/complete", post(complete))
}
