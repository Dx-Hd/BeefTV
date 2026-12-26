//! 本地媒体资源（`/api/resources`）512MB 流式上传、Range 206 下载、引用保护删除路由。

mod import;
mod playback;
pub(crate) mod upload;

use crate::{ApiError, ApiResult, AppState, DeletedPayload, ok};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{delete, get, post},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::ResourceRow,
    repo::{self, CreateResourceInput},
};
use beeftv_media::{
    probe, r2,
    storage::{LocalResourceStore, StorageError, StoredObject},
};
use beeftv_providers::client::SafeHttpClient;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::SeekFrom;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

pub(crate) const MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListResourcesQuery {
    #[serde(default = "default_resource_page_size")]
    page_size: i64,
    #[serde(default)]
    kind: Option<String>,
}

fn default_resource_page_size() -> i64 {
    50
}

async fn list_resources(
    State(state): State<AppState>,
    Query(query): Query<ListResourcesQuery>,
) -> ApiResult<Vec<ResourceRow>> {
    let items = repo::list_resources(
        state.db.pool(),
        &state.workspace_id,
        query.kind.as_deref(),
        query.page_size,
    )
    .await?;
    Ok(ok(items))
}

#[derive(Debug, Deserialize)]
struct ResourceContentQuery {
    #[serde(default)]
    proxy: Option<String>,
    #[serde(default)]
    variant: Option<String>,
}

async fn get_resource(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let item = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;
    let item = playback::recover(&state, item).await?;
    Ok(ok(json!({ "resource": item })))
}

/// 仅在存储明确关闭时落本地；无法读取配置时不能将上传误报为成功。
pub(crate) async fn maybe_offload_to_r2(
    data_dir: &std::path::Path,
    storage: &LocalResourceStore,
    workspace_id: &str,
    resource_id: &str,
    stored: &StoredObject,
) -> Result<Option<(String, String, String, String)>, AppError> {
    let cfg = r2::load_config(data_dir).map_err(AppError::internal)?;
    if !cfg.enabled {
        return Ok(None);
    }
    let r2_key = format!("beeftv/resources/{workspace_id}/{}", stored.object_key);
    let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
    let (_obj_url, public_base_url) = r2::upload_stored(&client, &cfg, &r2_key, stored)
        .await
        .map_err(|e| AppError::new(502, e.to_string()))?;
    let _ = storage.delete_object(&stored.object_key).await;
    let public_url = if public_base_url.is_empty() {
        format!("/api/resources/{resource_id}/content")
    } else {
        public_base_url
    };
    Ok(Some((cfg.endpoint, cfg.bucket, r2_key, public_url)))
}

async fn upload_resource(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> ApiResult<Value> {
    let key = upload::identity(&headers, "")?;
    let id = Uuid::new_v4().to_string();
    let upload = read_upload(&state, multipart, &id, false).await?;
    // 文件已接收完整。即使浏览器在等待回执时断线，也要完成登记或回收暂存对象。
    let row = tokio::spawn(async move {
        let _guard = upload::lock(&state, key.as_deref().unwrap_or(&id)).await;
        upload::commit(
            &state,
            upload,
            &id,
            key.as_deref(),
            repo::UploadSource::Multipart,
        )
        .await
    })
    .await
    .map_err(AppError::internal)??;
    Ok(ok(json!({ "resource": row })))
}

/// 上传的文件与其后出现的元数据一起提交；表单解析失败时由临时写入句柄清理。
pub(crate) struct Upload {
    pub stored: StoredObject,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
}

impl Upload {
    pub(crate) async fn persist(self, state: &AppState, id: &str) -> Result<ResourceRow, ApiError> {
        self.store(state, id, None, false).await
    }

    async fn store(
        self,
        state: &AppState,
        id: &str,
        receipt: Option<repo::UploadCommit<'_>>,
        auto: bool,
    ) -> Result<ResourceRow, ApiError> {
        let Self {
            stored,
            mut width,
            mut height,
            mut duration_ms,
        } = self;
        let mut transcode = false;
        let metadata = match stored.kind.as_str() {
            "video" => probe::probe_video(&stored.absolute_path).await.ok(),
            "audio" | "image" => probe::probe_local(&stored.absolute_path).await.ok(),
            _ => None,
        };
        if let Some(meta) = metadata {
            transcode = auto
                && stored.kind == "video"
                && matches!(meta.video_codec.as_str(), "hevc" | "mpeg4");
            if meta.width > 0 {
                width = i64::from(meta.width);
            }
            if meta.height > 0 {
                height = i64::from(meta.height);
            }
            if meta.duration_ms > 0 {
                duration_ms = meta.duration_ms;
            }
        }
        let row = persist(
            state,
            id,
            Upload {
                stored,
                width,
                height,
                duration_ms,
            },
            receipt,
        )
        .await?;
        if transcode && row.provider == "local" {
            return playback::automatic(state, row).await;
        }
        Ok(row)
    }
}

pub(crate) async fn read_upload(
    state: &AppState,
    mut multipart: Multipart,
    object_id: &str,
    team: bool,
) -> Result<Upload, ApiError> {
    let mut file = None;
    let mut kind = String::new();
    let (mut width, mut height, mut duration_ms) = (0, 0, 0);
    let mut total: usize = 0;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| AppError::bad_request("无效的表单上传请求"))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if matches!(name.as_str(), "kind" | "width" | "height" | "durationMs") {
            let mut raw = Vec::new();
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|_| AppError::bad_request("上传参数读取失败"))?
            {
                if raw.len() + chunk.len() > 128 {
                    return Err(AppError::bad_request("上传参数过长").into());
                }
                raw.extend_from_slice(&chunk);
            }
            let value = std::str::from_utf8(&raw)
                .map_err(|_| AppError::bad_request("无效的上传参数"))?
                .trim();
            if name == "kind" {
                kind = value.to_owned();
            } else if let Ok(n) = value.parse::<i64>()
                && n >= 0
            {
                match name.as_str() {
                    "width" => width = n,
                    "height" => height = n,
                    _ => duration_ms = n,
                }
            } else if team && !value.is_empty() {
                return Err(AppError::bad_request("媒体尺寸或时长无效").into());
            }
            continue;
        }
        if name == "file" || (!team && file.is_none() && field.file_name().is_some()) {
            if file.is_some() {
                return Err(AppError::bad_request("每次只能上传一个文件").into());
            }
            let mut writer = state
                .storage
                .begin_stream_write(
                    &state.workspace_id,
                    object_id,
                    field.file_name(),
                    field.content_type(),
                )
                .await
                .map_err(AppError::internal)?;
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|_| AppError::bad_request("读取上传文件分块失败"))?
            {
                total = total.saturating_add(chunk.len());
                if total > MAX_UPLOAD_BYTES {
                    return Err(AppError::new(413, "上传文件超过 512MB 上限").into());
                }
                writer
                    .write_chunk(&chunk)
                    .await
                    .map_err(AppError::internal)?;
            }
            file = Some(writer);
        }
    }

    let writer = file.ok_or_else(|| AppError::bad_request("缺少上传文件字段 file"))?;
    if total == 0 || (team && !matches!(kind.as_str(), "image" | "video" | "audio" | "file")) {
        return Err(AppError::bad_request("上传文件为空或媒体类型无效").into());
    }
    let mut stored = writer.finish().await.map_err(AppError::internal)?;
    if !kind.is_empty() {
        stored.kind = if team { kind } else { upload::kind(&kind) };
    }
    Ok(Upload {
        stored,
        width,
        height,
        duration_ms,
    })
}

pub(crate) async fn persist_resource(
    state: &AppState,
    id: &str,
    stored: StoredObject,
    width: i64,
    height: i64,
    duration_ms: i64,
) -> Result<ResourceRow, ApiError> {
    persist(
        state,
        id,
        Upload {
            stored,
            width,
            height,
            duration_ms,
        },
        None,
    )
    .await
}

async fn persist(
    state: &AppState,
    id: &str,
    upload: Upload,
    receipt: Option<repo::UploadCommit<'_>>,
) -> Result<ResourceRow, ApiError> {
    let Upload {
        stored,
        width,
        height,
        duration_ms,
    } = upload;
    let offload = match maybe_offload_to_r2(
        state.db.data_dir(),
        &state.storage,
        &state.workspace_id,
        id,
        &stored,
    )
    .await
    {
        Ok(offload) => offload,
        Err(err) => {
            let _ = state.storage.delete_object(&stored.object_key).await;
            return Err(err.into());
        }
    };
    let (provider, endpoint, bucket, object_key, public_url) = match &offload {
        Some((endpoint, bucket, key, url)) => {
            ("s3", endpoint.as_str(), bucket.as_str(), key, url.clone())
        }
        None => ("local", "", "", &stored.object_key, String::new()),
    };
    let result = repo::create_resource_with_receipt(
        state.db.pool(),
        &state.workspace_id,
        CreateResourceInput {
            id: Some(id.to_owned()),
            kind: stored.kind,
            provider: provider.to_owned(),
            object_key: object_key.clone(),
            public_url,
            mime_type: stored.mime_type,
            size: stored.size,
            width,
            height,
            duration_ms,
            etag: stored.etag,
        },
        endpoint,
        bucket,
        receipt,
    )
    .await;
    if result.is_err() {
        if offload.is_some() {
            if let (Ok(cfg), Ok(client)) = (
                r2::load_config(state.db.data_dir()),
                SafeHttpClient::from_env(),
            ) {
                let _ = r2::delete_object(&client, &cfg, object_key).await;
            }
        } else {
            let _ = state.storage.delete_object(object_key).await;
        }
    }
    Ok(result?)
}

fn parse_byte_range(range_hdr: &str, total_len: u64) -> Option<(u64, u64)> {
    let spec = range_hdr.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if total_len == 0 {
        return None;
    }
    if start_s.trim().is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_s.trim().is_empty() {
        total_len - 1
    } else {
        let parsed: u64 = end_s.trim().parse().ok()?;
        parsed.min(total_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn get_resource_content(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ResourceContentQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let proxy = query
        .proxy
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    serve_variant(
        &state,
        &id,
        &headers,
        proxy,
        query.variant.as_deref() == Some("playback"),
    )
    .await
}

pub(crate) async fn serve_resource(
    state: &AppState,
    id: &str,
    headers: &HeaderMap,
    proxy: bool,
) -> Result<Response, ApiError> {
    serve_variant(state, id, headers, proxy, false).await
}

async fn serve_variant(
    state: &AppState,
    id: &str,
    headers: &HeaderMap,
    proxy: bool,
    variant: bool,
) -> Result<Response, ApiError> {
    let mut row = repo::get_resource(state.db.pool(), &state.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;

    if row.status != "ready" {
        return Err(AppError::conflict("资源尚未就绪").into());
    }
    if row.provider == "s3" {
        let cfg = r2::load_config(state.db.data_dir())
            .map_err(|e| AppError::internal(std::io::Error::other(e.to_string())))?;
        let has_custom_public_url = !row.public_url.is_empty()
            && (row.public_url.starts_with("http://") || row.public_url.starts_with("https://"));
        let target_url = if has_custom_public_url {
            row.public_url.clone()
        } else {
            r2::resolve_read_url(&cfg, &row.object_key)
                .map_err(|e| AppError::new(502, e.to_string()))?
        };
        let is_cors_fetch = headers
            .get("sec-fetch-mode")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("cors"));
        let proxy_mode =
            proxy || (!has_custom_public_url && (row.kind == "image" || is_cors_fetch));
        if proxy_mode {
            let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
            let mut out_headers = reqwest::header::HeaderMap::new();
            if let Some(range_val) = headers.get(header::RANGE)
                && let Ok(range_str) = range_val.to_str()
                && let Ok(val) = reqwest::header::HeaderValue::from_str(range_str)
            {
                out_headers.insert(reqwest::header::RANGE, val);
            }
            let upstream_resp = client
                .send_json(reqwest::Method::GET, &target_url, out_headers, None)
                .await
                .map_err(|e| AppError::new(502, e.to_string()))?;
            let upstream_status = upstream_resp.status();
            if !upstream_status.is_success() {
                return Err(AppError::new(
                    502,
                    format!("读取对象存储资源失败 (HTTP {})", upstream_status.as_u16()),
                )
                .into());
            }
            let resp_status =
                StatusCode::from_u16(upstream_status.as_u16()).unwrap_or(StatusCode::OK);
            let mut builder = Response::builder()
                .status(resp_status)
                .header(header::CACHE_CONTROL, "private, max-age=300");
            let ct = upstream_resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if row.mime_type.trim().is_empty() {
                        "application/octet-stream"
                    } else {
                        row.mime_type.as_str()
                    }
                });
            if let Ok(ct_val) = HeaderValue::from_str(ct) {
                builder = builder.header(header::CONTENT_TYPE, ct_val);
            }
            for (src_name, dst_name) in [
                (reqwest::header::CONTENT_LENGTH, header::CONTENT_LENGTH),
                (reqwest::header::CONTENT_RANGE, header::CONTENT_RANGE),
                (reqwest::header::ACCEPT_RANGES, header::ACCEPT_RANGES),
            ] {
                if let Some(raw_val) = upstream_resp.headers().get(&src_name)
                    && let Ok(text) = raw_val.to_str()
                    && let Ok(hv) = HeaderValue::from_str(text)
                {
                    builder = builder.header(dst_name, hv);
                }
            }
            let etag = upstream_resp
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!row.etag.trim().is_empty()).then_some(row.etag.as_str()));
            if let Some(etag_str) = etag
                && let Ok(hv) = HeaderValue::from_str(etag_str)
            {
                builder = builder.header(header::ETAG, hv);
            }
            return builder
                .body(Body::from_stream(upstream_resp.bytes_stream()))
                .map_err(|e| AppError::internal(e).into());
        }
        let loc = HeaderValue::from_str(&target_url).map_err(AppError::internal)?;
        return Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, loc)
            .header(header::CACHE_CONTROL, "private, max-age=300")
            .body(Body::empty())
            .map_err(|e| AppError::internal(e).into());
    }

    let compatible = if variant {
        playback::open(state, &row).await?
    } else {
        None
    };
    if row.etag.is_empty() {
        row.etag = format!("\"{}\"", row.id);
    }
    let (mut file, total_len) = if let Some(copy) = compatible {
        row.mime_type = "video/mp4".into();
        row.etag = format!("\"{}:pb\"", row.etag.trim_matches('"'));
        copy
    } else {
        state
            .storage
            .open_file(&row.object_key)
            .await
            .map_err(|err| match err {
                StorageError::NotFound => AppError::not_found("资源文件缺失"),
                StorageError::InvalidObjectKey => AppError::bad_request("非法的资源存储路径"),
                StorageError::Io(e) => AppError::internal(e),
            })?
    };

    let content_type = HeaderValue::from_str(&row.mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));

    let cache = if state.security.require_auth {
        "private, no-store"
    } else if row.kind == "video" || variant {
        "private, no-cache"
    } else {
        "private, max-age=3600"
    };
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',')
                .any(|s| s.trim() == "*" || s.trim().trim_start_matches("W/") == row.etag)
        })
    {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, &row.etag)
            .header(header::CACHE_CONTROL, cache)
            .body(Body::empty())
            .map_err(|e| AppError::internal(e).into());
    }
    if headers
        .get(header::IF_RANGE)
        .is_none_or(|v| v.as_bytes() == row.etag.as_bytes())
        && let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
    {
        let Some((start, end)) = parse_byte_range(range_val, total_len) else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                .body(Body::empty())
                .map_err(|e| AppError::internal(e).into());
        };
        let chunk_len = end - start + 1;
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(AppError::internal)?;
        let limited = file.take(chunk_len);
        let stream = ReaderStream::new(limited);

        let mut resp = Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_LENGTH, chunk_len)
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total_len}"),
            )
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, cache);
        if !row.etag.is_empty()
            && let Ok(etag_val) = HeaderValue::from_str(&row.etag)
        {
            resp = resp.header(header::ETAG, etag_val);
        }
        return resp
            .body(Body::from_stream(stream))
            .map_err(|e| AppError::internal(e).into());
    }

    let stream = ReaderStream::new(file);
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, total_len)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, cache);
    if !row.etag.is_empty()
        && let Ok(etag_val) = HeaderValue::from_str(&row.etag)
    {
        resp = resp.header(header::ETAG, etag_val);
    }

    resp.body(Body::from_stream(stream))
        .map_err(|e| AppError::internal(e).into())
}

/// 删除资源（严格遵守 AGENTS.md 第 4 节）：
/// 1. 先检查项目/画布/快照/素材/任务/绑定/配音/文件夹引用；有引用则返回 409 并列出引用来源
/// 2. 无引用时先删物理对象；物理删除失败（非 NotFound）则返回 500，绝不删数据库行
async fn delete_resource(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<DeletedPayload> {
    let key = repo::resource_upload_key(state.db.pool(), &state.workspace_id, &id).await?;
    let _upload = upload::lock(&state, key.as_deref().unwrap_or(&id)).await;
    let existing = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;

    let refs = repo::find_resource_references(state.db.pool(), &state.workspace_id, &id).await?;
    if !refs.is_empty() {
        let mut details = BTreeMap::new();
        details.insert(
            "references".to_string(),
            serde_json::to_value(&refs).unwrap_or_default(),
        );
        return Err(AppError::conflict("资源仍被引用，无法删除")
            .with_details(details)
            .into());
    }

    let _playback = if existing.provider == "local" && existing.kind == "video" {
        let guard = playback::CACHE.lock().await;
        if let Some(current) = repo::get_resource(state.db.pool(), &state.workspace_id, &id).await?
        {
            playback::discard(&state, &current).await?;
        }
        Some(guard)
    } else {
        None
    };
    if !existing.object_key.is_empty() {
        if existing.provider == "s3" {
            let cfg = r2::load_config(state.db.data_dir())
                .map_err(|e| AppError::internal(std::io::Error::other(e.to_string())))?;
            let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
            r2::delete_object(&client, &cfg, &existing.object_key)
                .await
                .map_err(|e| AppError::new(502, e.to_string()))?;
        } else {
            state
                .storage
                .delete_object(&existing.object_key)
                .await
                .map_err(AppError::internal)?;
        }
    }

    let _ = repo::delete_resource(state.db.pool(), &state.workspace_id, &id).await?;
    Ok(ok(DeletedPayload { deleted: true }))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/resources",
            get(list_resources)
                .post(upload_resource)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route(
            "/resources/upload",
            post(upload_resource).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/resources/import", post(import::from_url))
        .route("/resources/{id}", get(get_resource).delete(delete_resource))
        .route("/resources/{id}/content", get(get_resource_content))
        .route("/resources/{id}/file", get(get_resource_content))
        .route("/resources/{id}/playback", post(playback::prepare))
        .route("/resources/playback-cache", delete(playback::clear))
}
