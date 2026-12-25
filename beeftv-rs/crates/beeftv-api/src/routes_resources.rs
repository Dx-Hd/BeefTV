//! 本地媒体资源（`/api/resources`）512MB 流式上传、Range 206 下载、引用保护删除路由。

use crate::{ok, ApiError, ApiResult, AppState, DeletedPayload};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::Response,
    routing::{get, post},
    Router,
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
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::SeekFrom;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

const MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;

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
}

async fn get_resource(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let item = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;
    Ok(ok(json!({ "resource": item })))
}

/// 流式 Multipart 上传（上限 512MB）：逐块落盘并计算 SHA-256 ETag。
/// 若已启用 Cloudflare R2，则上传对象并移除本地副本（为 1核1G VPS 节省磁盘与带宽）。
pub(crate) async fn maybe_offload_to_r2(
    data_dir: &std::path::Path,
    storage: &LocalResourceStore,
    workspace_id: &str,
    resource_id: &str,
    stored: &StoredObject,
) -> Result<Option<(String, String, String, String)>, AppError> {
    let cfg = match r2::load_config(data_dir) {
        Ok(c) if c.enabled => c,
        _ => return Ok(None),
    };
    let r2_key = format!("beeftv/resources/{workspace_id}/{}", stored.object_key);
    let bytes = tokio::fs::read(&stored.absolute_path)
        .await
        .map_err(AppError::internal)?;
    let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
    let (_obj_url, public_base_url) =
        r2::upload_bytes(&client, &cfg, &r2_key, bytes, &stored.mime_type)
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
    mut multipart: Multipart,
) -> ApiResult<Value> {
    let mut stored_opt = None;
    let mut explicit_kind: Option<String> = None;
    let mut explicit_width: Option<i64> = None;
    let mut explicit_height: Option<i64> = None;
    let mut explicit_duration_ms: Option<i64> = None;
    let resource_id = Uuid::new_v4().to_string();

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| AppError::bad_request("无效的表单上传请求"))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "kind" {
            if let Ok(val) = field.text().await {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    explicit_kind = Some(trimmed.to_string());
                }
            }
            continue;
        }
        if name == "width" {
            if let Ok(val) = field.text().await
                && let Ok(parsed) = val.trim().parse::<i64>()
                && parsed >= 0
            {
                explicit_width = Some(parsed);
            }
            continue;
        }
        if name == "height" {
            if let Ok(val) = field.text().await
                && let Ok(parsed) = val.trim().parse::<i64>()
                && parsed >= 0
            {
                explicit_height = Some(parsed);
            }
            continue;
        }
        if name == "durationMs" {
            if let Ok(val) = field.text().await
                && let Ok(parsed) = val.trim().parse::<i64>()
                && parsed >= 0
            {
                explicit_duration_ms = Some(parsed);
            }
            continue;
        }
        if name == "file" || (stored_opt.is_none() && field.file_name().is_some()) {
            let file_name = field.file_name().map(ToOwned::to_owned);
            let content_type = field.content_type().map(ToOwned::to_owned);
            let mut writer = state
                .storage
                .begin_stream_write(
                    &state.workspace_id,
                    &resource_id,
                    file_name.as_deref(),
                    content_type.as_deref(),
                )
                .await
                .map_err(AppError::internal)?;

            let mut total: usize = 0;
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|_| AppError::bad_request("读取上传文件分块失败"))?
            {
                total = total.saturating_add(chunk.len());
                if total > MAX_UPLOAD_BYTES {
                    return Err(AppError::new(413, "上传文件超过 512MB 上限").into());
                }
                writer.write_chunk(&chunk).await.map_err(AppError::internal)?;
            }
            stored_opt = Some(writer.finish().await.map_err(AppError::internal)?);
        }
    }

    let stored = stored_opt.ok_or_else(|| AppError::bad_request("缺少上传文件字段 file"))?;
    let kind = explicit_kind.unwrap_or_else(|| stored.kind.clone());

    let (probed_w, probed_h, probed_d) = if matches!(kind.as_str(), "video" | "audio" | "image") {
        match probe::probe_local(&stored.absolute_path).await {
            Ok(meta) => (meta.width as i64, meta.height as i64, meta.duration_ms),
            Err(_) => (0, 0, 0),
        }
    } else {
        (0, 0, 0)
    };
    let width = if probed_w > 0 {
        probed_w
    } else {
        explicit_width.unwrap_or(0)
    };
    let height = if probed_h > 0 {
        probed_h
    } else {
        explicit_height.unwrap_or(0)
    };
    let duration_ms = if probed_d > 0 {
        probed_d
    } else {
        explicit_duration_ms.unwrap_or(0)
    };

    let r2_offload = maybe_offload_to_r2(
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

    let row = match repo::create_resource(
        state.db.pool(),
        &state.workspace_id,
        CreateResourceInput {
            id: Some(resource_id.clone()),
            kind,
            provider: provider.clone(),
            object_key: object_key.clone(),
            public_url: public_url.clone(),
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
        Ok(r) => r,
        Err(err) => {
            if let Some((_, _, r2_key, _)) = &r2_offload {
                if let (Ok(cfg), Ok(client)) = (
                    r2::load_config(state.db.data_dir()),
                    SafeHttpClient::from_env(),
                ) {
                    let _ = r2::delete_object(&client, &cfg, r2_key).await;
                }
            } else {
                let _ = state.storage.delete_object(&stored.object_key).await;
            }
            return Err(err.into());
        }
    };

    let row = if let Some((endpoint, bucket, r2_key, pub_url)) = r2_offload {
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
        .unwrap_or(row)
    } else {
        row
    };

    Ok(ok(json!({ "resource": row })))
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
    let row = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;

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
        let proxy_mode = query
            .proxy
            .as_deref()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            || (!has_custom_public_url && (row.kind == "image" || is_cors_fetch));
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
            let resp_status = StatusCode::from_u16(upstream_status.as_u16())
                .unwrap_or(StatusCode::OK);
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

    let (mut file, total_len) = state
        .storage
        .open_file(&row.object_key)
        .await
        .map_err(|err| match err {
            StorageError::NotFound => AppError::not_found("资源文件缺失"),
            StorageError::InvalidObjectKey => AppError::bad_request("非法的资源存储路径"),
            StorageError::Io(e) => AppError::internal(e),
        })?;

    let content_type = HeaderValue::from_str(&row.mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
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
            .header(header::CACHE_CONTROL, "private, max-age=3600");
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
        .header(header::CACHE_CONTROL, "private, max-age=3600");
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
    let existing = repo::get_resource(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("资源不存在"))?;

    let refs =
        repo::find_resource_references(state.db.pool(), &state.workspace_id, &id).await?;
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

pub fn routes() -> Router<AppState> {
    Router::new()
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
        .route(
            "/resources/{id}",
            get(get_resource).delete(delete_resource),
        )
        .route("/resources/{id}/content", get(get_resource_content))
        .route("/resources/{id}/file", get(get_resource_content))
}
