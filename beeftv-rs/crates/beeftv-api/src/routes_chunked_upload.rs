//! 本地媒体分片上传路由（1:1 兼容 `backend/internal/handler/resource_upload_session.go`）：
//! - `POST /api/resources/uploads`：初始化分片会话（单文件 1..=512 MiB，分片 4 MiB）
//! - `PUT /api/resources/uploads/{id}/chunks/{index}`：接收分片并原子落盘
//! - `POST /api/resources/uploads/{id}/complete`：校验齐全与总字节数后流式合并进 `LocalResourceStore`

use crate::{ok, ApiResult, AppState};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    routing::{post, put},
    Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::repo::{self, CreateResourceInput};
use beeftv_media::probe;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path as FsPath, PathBuf};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const MIN_UPLOAD_BYTES: i64 = 1;
const MAX_UPLOAD_BYTES: i64 = 512 * 1024 * 1024;
const CHUNK_SIZE_BYTES: i64 = 4 * 1024 * 1024;
const MAX_CHUNK_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadSessionMeta {
    upload_id: String,
    workspace_id: String,
    file_name: String,
    kind: String,
    size: i64,
    chunk_size: i64,
    chunk_count: i64,
    width: i64,
    height: i64,
    duration_ms: i64,
    idempotency_key: String,
}

fn validate_upload_id(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::bad_request("无效的上传会话 ID"));
    }
    Ok(trimmed.to_string())
}

fn upload_session_dir(storage_root: &FsPath, upload_id: &str) -> PathBuf {
    storage_root.join(".uploads").join(upload_id)
}

fn chunk_part_path(dir: &FsPath, index: i64) -> PathBuf {
    dir.join(format!("chunk-{index}.part"))
}

async fn load_session_meta(
    storage_root: &FsPath,
    workspace_id: &str,
    upload_id: &str,
) -> Result<(PathBuf, UploadSessionMeta), AppError> {
    let safe_id = validate_upload_id(upload_id)?;
    let dir = upload_session_dir(storage_root, &safe_id);
    let meta_path = dir.join("meta.json");
    let raw = fs::read_to_string(&meta_path)
        .await
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => AppError::not_found("上传会话不存在或已过期"),
            _ => AppError::internal(err),
        })?;
    let meta: UploadSessionMeta = serde_json::from_str(&raw)
        .map_err(|_| AppError::internal(std::io::Error::other("上传会话元数据损坏")))?;
    if meta.workspace_id != workspace_id {
        return Err(AppError::not_found("上传会话不存在"));
    }
    Ok((dir, meta))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartUploadRequest {
    #[serde(default)]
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
    #[serde(default)]
    idempotency_key: String,
}

async fn start_chunked_upload(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<StartUploadRequest>,
) -> ApiResult<Value> {
    if req.size < MIN_UPLOAD_BYTES || req.size > MAX_UPLOAD_BYTES {
        return Err(AppError::bad_request("文件大小须在 1 字节至 512MB 之间").into());
    }
    let chunk_count = (req.size + CHUNK_SIZE_BYTES - 1) / CHUNK_SIZE_BYTES;
    let upload_id = Uuid::new_v4().to_string();
    let dir = upload_session_dir(state.storage.root(), &upload_id);
    fs::create_dir_all(&dir).await.map_err(AppError::internal)?;

    let idempotency_key = if !req.idempotency_key.trim().is_empty() {
        req.idempotency_key.trim().to_string()
    } else {
        headers
            .get("x-idempotency-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string()
    };

    let meta = UploadSessionMeta {
        upload_id: upload_id.clone(),
        workspace_id: state.workspace_id.clone(),
        file_name: req.file_name.trim().to_string(),
        kind: req.kind.trim().to_string(),
        size: req.size,
        chunk_size: CHUNK_SIZE_BYTES,
        chunk_count,
        width: req.width.max(0),
        height: req.height.max(0),
        duration_ms: req.duration_ms.max(0),
        idempotency_key,
    };
    let meta_bytes = serde_json::to_vec(&meta).map_err(AppError::internal)?;
    let meta_tmp = dir.join(".meta.tmp");
    let mut f = fs::File::create(&meta_tmp)
        .await
        .map_err(AppError::internal)?;
    f.write_all(&meta_bytes).await.map_err(AppError::internal)?;
    f.sync_all().await.map_err(AppError::internal)?;
    drop(f);
    fs::rename(&meta_tmp, dir.join("meta.json"))
        .await
        .map_err(AppError::internal)?;

    Ok(ok(json!({
        "uploadId": upload_id,
        "chunkSize": CHUNK_SIZE_BYTES,
        "chunkCount": chunk_count,
        "received": []
    })))
}

async fn put_upload_chunk(
    State(state): State<AppState>,
    Path((id, index)): Path<(String, i64)>,
    body: Bytes,
) -> ApiResult<Value> {
    let (dir, meta) = load_session_meta(state.storage.root(), &state.workspace_id, &id).await?;
    if index < 0 || index >= meta.chunk_count {
        return Err(AppError::bad_request("无效的分片序号").into());
    }
    if body.is_empty() || (body.len() as i64) > meta.chunk_size {
        return Err(AppError::bad_request("分片大小无效或超过上限").into());
    }

    let part_path = chunk_part_path(&dir, index);
    let tmp_path = dir.join(format!(".chunk-{index}-{}.tmp", Uuid::new_v4()));
    let mut file = fs::File::create(&tmp_path)
        .await
        .map_err(AppError::internal)?;
    file.write_all(&body).await.map_err(AppError::internal)?;
    file.sync_all().await.map_err(AppError::internal)?;
    drop(file);
    if let Err(err) = fs::rename(&tmp_path, &part_path).await {
        let _ = fs::remove_file(&tmp_path).await;
        return Err(AppError::internal(err).into());
    }

    Ok(ok(json!({ "index": index })))
}

async fn complete_chunked_upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let (dir, meta) = load_session_meta(state.storage.root(), &state.workspace_id, &id).await?;

    let mut total_size: i64 = 0;
    for index in 0..meta.chunk_count {
        let part_path = chunk_part_path(&dir, index);
        let part_meta = fs::metadata(&part_path)
            .await
            .map_err(|_| AppError::bad_request(format!("缺少上传分片: {index}")))?;
        total_size = total_size.saturating_add(part_meta.len() as i64);
    }
    if total_size != meta.size {
        return Err(AppError::bad_request(format!(
            "上传分片总大小不匹配（期望 {}，实际 {}）",
            meta.size, total_size
        ))
        .into());
    }

    let resource_id = Uuid::new_v4().to_string();
    let filename = if meta.file_name.is_empty() {
        None
    } else {
        Some(meta.file_name.as_str())
    };
    let mut writer = state
        .storage
        .begin_stream_write(&state.workspace_id, &resource_id, filename, None)
        .await
        .map_err(AppError::internal)?;

    for index in 0..meta.chunk_count {
        let part_path = chunk_part_path(&dir, index);
        let bytes = fs::read(&part_path).await.map_err(AppError::internal)?;
        writer
            .write_chunk(&bytes)
            .await
            .map_err(AppError::internal)?;
    }
    let stored = writer.finish().await.map_err(AppError::internal)?;

    let kind = if !meta.kind.is_empty() {
        meta.kind.clone()
    } else {
        stored.kind.clone()
    };

    let (width, height, duration_ms) = if matches!(kind.as_str(), "video" | "audio" | "image") {
        match probe::probe_local(&stored.absolute_path).await {
            Ok(info) => (
                if info.width > 0 {
                    info.width as i64
                } else {
                    meta.width
                },
                if info.height > 0 {
                    info.height as i64
                } else {
                    meta.height
                },
                if info.duration_ms > 0 {
                    info.duration_ms
                } else {
                    meta.duration_ms
                },
            ),
            Err(_) => (meta.width, meta.height, meta.duration_ms),
        }
    } else {
        (meta.width, meta.height, meta.duration_ms)
    };

    let r2_offload = crate::routes_resources::maybe_offload_to_r2(
        state.db.data_dir(),
        &state.storage,
        &state.workspace_id,
        &resource_id,
        &stored,
    )
    .await?;

    let (provider, object_key, public_url) = match &r2_offload {
        Some((_, _, r2_key, pub_url)) => ("s3".to_string(), r2_key.clone(), pub_url.clone()),
        None => ("local".to_string(), stored.object_key.clone(), String::new()),
    };

    let resource = match repo::create_resource(
        state.db.pool(),
        &state.workspace_id,
        CreateResourceInput {
            id: Some(resource_id.clone()),
            kind,
            provider,
            object_key,
            public_url,
            mime_type: stored.mime_type,
            size: stored.size,
            width,
            height,
            duration_ms,
            etag: stored.etag,
        },
    )
    .await
    {
        Ok(row) => row,
        Err(err) => {
            if let Some((_, _, r2_key, _)) = &r2_offload {
                if let (Ok(cfg), Ok(client)) = (
                    beeftv_media::r2::load_config(state.db.data_dir()),
                    beeftv_providers::client::SafeHttpClient::from_env(),
                ) {
                    let _ = beeftv_media::r2::delete_object(&client, &cfg, r2_key).await;
                }
            } else {
                let _ = state.storage.delete_object(&stored.object_key).await;
            }
            return Err(err.into());
        }
    };

    let resource = if let Some((endpoint, bucket, r2_key, pub_url)) = r2_offload {
        repo::update_resource_storage(
            state.db.pool(),
            &state.workspace_id,
            &resource_id,
            "s3",
            &endpoint,
            &bucket,
            &r2_key,
            &pub_url,
        )
        .await?
        .unwrap_or(resource)
    } else {
        resource
    };

    let _ = fs::remove_dir_all(&dir).await;
    Ok(ok(json!({ "resource": resource })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/resources/uploads", post(start_chunked_upload))
        .route(
            "/resources/uploads/{id}/chunks/{index}",
            put(put_upload_chunk).layer(DefaultBodyLimit::max(MAX_CHUNK_BODY_BYTES)),
        )
        .route(
            "/resources/uploads/{id}/complete",
            post(complete_chunked_upload),
        )
}
