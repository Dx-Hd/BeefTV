//! 本地媒体资源（`/api/resources`）512MB 流式上传、Range 206 下载、引用保护删除路由。

pub(crate) mod cleanup;
mod import;
pub(crate) mod playback;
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
    storage::{StorageError, StoredObject},
};
use beeftv_providers::client::SafeHttpClient;
use serde::Deserialize;
use serde_json::{Value, json};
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
pub(crate) struct ResourceContentQuery {
    #[serde(default)]
    proxy: Option<String>,
    #[serde(default)]
    pub(crate) variant: Option<String>,
}

async fn get_resource(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let item = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;
    let item = playback::recover(&state, item).await?;
    Ok(ok(json!({ "resource": item })))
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
    // 参考素材存储只为需要链接的生成协议创建副本，不能替代工作区原件。
    let result = repo::publish_upload(
        state.db.pool(),
        &state.workspace_id,
        CreateResourceInput {
            id: Some(id.to_owned()),
            kind: stored.kind,
            provider: "local".into(),
            object_key: stored.object_key.clone(),
            public_url: String::new(),
            mime_type: stored.mime_type,
            size: stored.size,
            width,
            height,
            duration_ms,
            etag: stored.etag,
        },
        receipt,
        state.security.require_auth,
    )
    .await;
    if result.is_err() {
        let _ = state.storage.delete_object(&stored.object_key).await;
    }
    let row = result?;
    beeftv_tasks::delivery::preview::schedule(&state.db, &state.storage, &row);
    Ok(row)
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

fn legacy_storage(
    state: &AppState,
    row: &ResourceRow,
) -> Result<r2::ReferenceStorageConfig, AppError> {
    if !row
        .object_key
        .starts_with(&format!("beeftv/resources/{}/", row.user_id))
    {
        return Err(AppError::conflict("原对象不属于此工作区，已保留资源记录"));
    }
    r2::load_config(state.db.data_dir()).map_err(|_| AppError::conflict("无法读取原对象存储配置"))
}

fn storage_mismatch(_: r2::R2Error) -> AppError {
    AppError::conflict("当前存储配置与资源原位置不匹配，请恢复原端点、存储桶及分发配置")
}

fn not_modified(headers: &HeaderMap, etag: Option<&str>) -> bool {
    let weak = etag.map(|s| s.trim_start_matches("W/"));
    headers.get_all(header::IF_NONE_MATCH).iter().any(|h| {
        h.to_str().is_ok_and(|v| {
            v.split(',').any(|raw| {
                let value = raw.trim();
                value == "*" || Some(value.trim_start_matches("W/")) == weak
            })
        })
    })
}

fn matches_if_range(value: &HeaderValue, response: &HeaderMap) -> bool {
    let raw = value.as_bytes();
    if raw.starts_with(b"W/") {
        return false;
    }
    let name = if raw.starts_with(b"\"") {
        header::ETAG
    } else {
        header::LAST_MODIFIED
    };
    response.get(name) == Some(value)
}

fn valid_partial(headers: &HeaderMap, response: &reqwest::Response) -> bool {
    let Some(requested) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((range, total)) = response
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|h| h.to_str().ok()?.strip_prefix("bytes ")?.split_once('/'))
    else {
        return false;
    };
    let Some((start, end)) = total
        .parse()
        .ok()
        .and_then(|n| parse_byte_range(requested, n))
    else {
        return false;
    };
    range == format!("{start}-{end}")
        && response
            .content_length()
            .is_none_or(|n| n == end - start + 1)
}

// Old S3 objects may have changed outside the local database. Only an origin
// validator describes these bytes. Never forward the member's credentials.
async fn proxy_object(
    target: &str,
    row: &ResourceRow,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let client = SafeHttpClient::from_env()
        .map_err(AppError::internal)?
        .for_origin(target)
        .map_err(|_| AppError::conflict("资源读取地址无效"))?;
    let mut request = HeaderMap::new();
    request.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    if let Some(tag) = headers.get(header::IF_NONE_MATCH) {
        request.insert(header::IF_NONE_MATCH, tag.clone());
    }
    if let Some(range) = headers.get(header::RANGE) {
        request.insert(header::RANGE, range.clone());
        if let Some(tag) = headers.get(header::IF_RANGE) {
            request.insert(header::IF_RANGE, tag.clone());
        }
    }
    let read = async |h| {
        client
            .send_json(reqwest::Method::GET, target, h, None)
            .await
            .map_err(|_| AppError::new(502, "读取原对象存储资源失败"))
    };
    let mut source = read(request.clone()).await?;
    if matches!(
        source.status(),
        StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE
    ) && request
        .get(header::IF_RANGE)
        .is_some_and(|tag| !matches_if_range(tag, source.headers()))
    {
        // Some compatible stores ignore If-Range, including when the new object
        // is shorter and the old offset no longer exists.
        drop(source);
        request.remove(header::RANGE);
        request.remove(header::IF_RANGE);
        source = read(request.clone()).await?;
    }
    let status = source.status();
    let meta = source.headers();
    let mut builder = Response::builder().header(header::CACHE_CONTROL, "private, no-cache");
    for name in [header::ETAG, header::LAST_MODIFIED, header::ACCEPT_RANGES] {
        if let Some(value) = meta.get(&name) {
            builder = builder.header(name, value);
        }
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE && request.contains_key(header::RANGE) {
        if let Some(total) = meta.get(header::CONTENT_RANGE).and_then(|v| {
            v.to_str()
                .ok()?
                .strip_prefix("bytes */")?
                .parse::<u64>()
                .ok()
        }) {
            builder = builder.header(header::CONTENT_RANGE, format!("bytes */{total}"));
        }
        return builder
            .status(status)
            .body(Body::empty())
            .map_err(|e| AppError::internal(e).into());
    }
    if (status == StatusCode::NOT_MODIFIED && request.contains_key(header::IF_NONE_MATCH))
        || (matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT)
            && not_modified(
                headers,
                meta.get(header::ETAG).and_then(|v| v.to_str().ok()),
            ))
    {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .map_err(|e| AppError::internal(e).into());
    }
    match status {
        StatusCode::OK if !meta.contains_key(header::CONTENT_RANGE) => {}
        StatusCode::PARTIAL_CONTENT if valid_partial(&request, &source) => {}
        _ => {
            return Err(AppError::new(
                502,
                format!("读取对象存储资源失败 (HTTP {})", status.as_u16()),
            )
            .into());
        }
    }
    let mime = meta
        .get(header::CONTENT_TYPE)
        .cloned()
        .or_else(|| {
            HeaderValue::from_str(row.mime_type.trim())
                .ok()
                .filter(|h| !h.is_empty())
        })
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    builder = builder.status(status).header(header::CONTENT_TYPE, mime);
    for name in [header::CONTENT_LENGTH, header::CONTENT_RANGE] {
        if let Some(value) = meta.get(&name) {
            builder = builder.header(name, value);
        }
    }
    builder
        .body(Body::from_stream(source.bytes_stream()))
        .map_err(|e| AppError::internal(e).into())
}

pub(crate) async fn thumbnail(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let row = repo::get_resource(s.db.pool(), &s.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;
    let preview = beeftv_tasks::delivery::preview::get(&s.db, &s.storage, &row).await?;
    let cached = not_modified(&headers, Some(&preview.etag));
    let builder = Response::builder()
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::VARY, "Authorization, Cookie, X-Beeftv-Session")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ETAG, preview.etag);
    if cached {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .map_err(|e| AppError::internal(e).into());
    }
    builder
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CONTENT_LENGTH, preview.bytes.len())
        .body(Body::from(preview.bytes))
        .map_err(|e| AppError::internal(e).into())
}

pub(crate) async fn serve_variant(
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
        let cfg = legacy_storage(state, &row)?;
        let target_url = r2::bound_read_url(
            &cfg,
            &row.endpoint,
            &row.bucket,
            &row.object_key,
            &row.public_url,
        )
        .map_err(storage_mismatch)?;
        let has_custom_public_url = row.public_url == target_url;
        let is_cors_fetch = headers
            .get("sec-fetch-mode")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("cors"));
        let proxy_mode =
            proxy || (!has_custom_public_url && (row.kind == "image" || is_cors_fetch));
        if proxy_mode {
            return proxy_object(&target_url, &row, headers).await;
        }
        let loc = HeaderValue::from_str(&target_url).map_err(AppError::internal)?;
        return Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, loc)
            .header(header::CACHE_CONTROL, "private, max-age=300")
            .body(Body::empty())
            .map_err(|e| AppError::internal(e).into());
    }

    beeftv_tasks::delivery::check_local_source(&state.db, &state.storage, &row).await?;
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
    if not_modified(headers, Some(&row.etag)) {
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
    tokio::spawn(async move { cleanup::resource(&state, &id).await })
        .await
        .map_err(AppError::internal)??;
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
        .route("/resources/{id}/thumbnail", get(thumbnail))
        .route("/resources/{id}/playback", post(playback::prepare))
        .route("/resources/playback-cache", delete(playback::clear))
}
