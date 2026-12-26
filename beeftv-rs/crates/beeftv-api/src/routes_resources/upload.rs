//! 同工作区同操作号串行核对，数据库唯一索引继续防止跨进程重复登记。
use super::{ApiError, AppError, AppState, HeaderMap, ResourceRow, StorageError, Upload, repo};
use beeftv_core::password::sha256_hex;
use sha2::{Digest, Sha256};
use std::hash::{DefaultHasher, Hash, Hasher};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, MutexGuard};

static LOCKS: [Mutex<()>; 128] = [const { Mutex::const_new(()) }; 128];

fn lock_slot(state: &AppState, key: &str) -> usize {
    let mut h = DefaultHasher::new();
    (&state.workspace_id, key).hash(&mut h);
    h.finish() as usize % LOCKS.len()
}

pub(crate) async fn lock(state: &AppState, key: &str) -> MutexGuard<'static, ()> {
    LOCKS[lock_slot(state, key)].lock().await
}

pub(crate) async fn lock_resources(
    state: &AppState,
    ids: &[&str],
) -> Result<Vec<MutexGuard<'static, ()>>, ApiError> {
    let keys = repo::resource_lock_keys(state.db.pool(), &state.workspace_id, ids).await?;
    // 不同操作号可能在同一把锁上。按实际锁槽去重和排序，避免相互等待或重复加锁。
    let slots: std::collections::BTreeSet<_> =
        keys.iter().map(|key| lock_slot(state, key)).collect();
    let mut guards = Vec::with_capacity(slots.len());
    for slot in slots {
        guards.push(LOCKS[slot].lock().await);
    }
    Ok(guards)
}

pub(crate) fn identity(headers: &HeaderMap, body: &str) -> Result<Option<String>, AppError> {
    if headers.get_all("x-idempotency-key").iter().count() > 1 {
        return Err(AppError::bad_request("上传操作号重复"));
    }
    let header = headers
        .get("x-idempotency-key")
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| AppError::bad_request("无效上传操作号"))?
        .unwrap_or("")
        .trim();
    let body = body.trim();
    if !header.is_empty() && !body.is_empty() && header != body {
        return Err(AppError::bad_request("上传操作号不一致"));
    }
    let value = if body.is_empty() { header } else { body };
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > 1024 || value.chars().any(char::is_control) {
        return Err(AppError::bad_request("上传操作号无效"));
    }
    Ok(Some(sha256_hex(value)))
}

pub(crate) fn kind(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "video" => "video",
        "image" => "image",
        "audio" => "audio",
        _ => "file",
    }
    .into()
}

pub(crate) fn conflict() -> AppError {
    AppError::conflict("上传操作号已用于其他文件或参数")
}

async fn matches_file(s: &AppState, row: &ResourceRow, upload: &Upload) -> Result<bool, ApiError> {
    if row.kind != upload.stored.kind || row.size != upload.stored.size {
        return Ok(false);
    }
    let digest = row.etag.trim_matches('"');
    let incoming = upload.stored.etag.trim_matches('"');
    if digest.len() == 64 && digest.bytes().all(|d| d.is_ascii_hexdigit()) {
        return Ok(digest.eq_ignore_ascii_case(incoming));
    }
    // Go 的本地资源可没有 ETag，重试时不能只靠长度判定文件相同。
    if row.status == "ready" && row.provider == "local" {
        match s.storage.open_file(&row.object_key).await {
            Ok((mut file, n)) if n == row.size as u64 => {
                let mut hash = Sha256::new();
                let mut buf = vec![0; 64 << 10];
                loop {
                    let n = file.read(&mut buf).await.map_err(AppError::internal)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
                return Ok(hex::encode(hash.finalize()) == incoming);
            }
            Ok(_) | Err(StorageError::NotFound) => {}
            Err(e) => return Err(AppError::internal(e).into()),
        }
    }
    let old = row.mime_type.split(';').next().unwrap_or_default().trim();
    let new = upload
        .stored
        .mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    Ok(old.is_empty()
        || old.eq_ignore_ascii_case(new)
        || [old, new].contains(&"application/octet-stream"))
}

pub(crate) async fn present(s: &AppState, row: &ResourceRow) -> Result<bool, ApiError> {
    if row.status != "ready" {
        return Ok(false);
    }
    if row.provider != "local" {
        return Ok(true);
    }
    match s.storage.open_file(&row.object_key).await {
        Ok((_, n)) if n == row.size as u64 => Ok(true),
        Ok(_) | Err(StorageError::NotFound) => Ok(false),
        Err(err) => Err(AppError::internal(err).into()),
    }
}

async fn inspect(
    s: &AppState,
    key: &str,
    source: repo::UploadSource<'_>,
    upload: &Upload,
) -> Result<Option<ResourceRow>, ApiError> {
    if !matches!(source, repo::UploadSource::Session(_))
        && repo::session_for_key(s.db.pool(), &s.workspace_id, key)
            .await?
            .is_some_and(|r| r.resource_id.is_none())
    {
        return Err(AppError::conflict("相同操作号的分片上传尚未完成").into());
    }
    let row = repo::resource_by_upload_key(s.db.pool(), &s.workspace_id, key).await?;
    if let Some(ref existing) = row {
        if !matches_file(s, existing, upload).await? {
            return Err(conflict().into());
        }
        if !matches!(existing.status.as_str(), "ready" | "pending" | "failed") {
            return Err(AppError::conflict("该资源不能重新上传").into());
        }
    }
    Ok(row)
}

pub(crate) async fn commit(
    s: &AppState,
    upload: Upload,
    id: &str,
    key: Option<&str>,
    source: repo::UploadSource<'_>,
) -> Result<ResourceRow, ApiError> {
    let Some(key) = key else {
        return upload.store(s, id, None, true).await;
    };
    let inspect = async {
        let existing = inspect(s, key, source, &upload).await?;
        let replay = match existing.as_ref() {
            Some(r) => present(s, r).await?,
            None => false,
        };
        Ok::<_, ApiError>((existing, replay))
    }
    .await;
    let old = match inspect {
        Ok((old, false)) => old,
        result => {
            s.storage
                .delete_object(&upload.stored.object_key)
                .await
                .map_err(AppError::internal)?;
            let (existing, _) = result?;
            return existing.ok_or_else(|| conflict().into());
        }
    };
    let retry = old.as_ref();
    let id = retry.map_or(id, |r| r.id.as_str());
    let receipt = repo::UploadCommit { key, source, retry };
    let checksum = upload.stored.etag.clone();
    let kind = upload.stored.kind.clone();
    match upload.store(s, id, Some(receipt), true).await {
        Ok(saved) => Ok(saved),
        Err(err) => {
            if let Some(other) =
                repo::resource_by_upload_key(s.db.pool(), &s.workspace_id, key).await?
                && other.etag == checksum
                && other.kind == kind
                && present(s, &other).await?
            {
                return Ok(other);
            }
            Err(err)
        }
    }
}
