//! 远程 URL 仅在本次下载内存中使用，重放凭据为请求摘要，签名参数不出现在资源记录、回复和日志中。
use super::{
    ApiError, ApiResult, AppError, AppState, HeaderMap, MAX_UPLOAD_BYTES, ResourceRow,
    SafeHttpClient, State, Upload, Value, header, json, ok, repo, upload,
};
use axum::{body::to_bytes, extract::Request};
use beeftv_core::password::sha256_hex;
use beeftv_media::storage::infer_kind;
use beeftv_providers::{client::ProviderClientError, outbound::OutboundPolicy};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use url::Url;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Remote {
    url: String,
    kind: String,
    #[serde(default)]
    width: i64,
    #[serde(default)]
    height: i64,
    #[serde(default)]
    duration_ms: i64,
}

fn invalid() -> AppError {
    AppError::bad_request("远程资源地址无效或访问受限")
}
fn too_large() -> AppError {
    AppError::new(413, "远程资源超过 512MB 上限")
}
fn transfer_failed() -> AppError {
    AppError::new(502, "远程资源下载失败，请检查地址或稍后重试")
}

fn media_type(prefix: &[u8], declared: &str, kind: &str) -> Result<String, AppError> {
    let mime = if let Ok(format) = image::guess_format(prefix) {
        format.to_mime_type()
    } else if prefix.get(4..8) == Some(b"ftyp") {
        if kind == "audio" {
            "audio/mp4"
        } else {
            "video/mp4"
        }
    } else if prefix.starts_with(b"\x1aE\xdf\xa3") {
        if kind == "audio" {
            "audio/webm"
        } else {
            "video/webm"
        }
    } else if prefix.starts_with(b"RIFF") && prefix.get(8..12) == Some(b"WAVE") {
        "audio/wav"
    } else if prefix.starts_with(b"ID3") {
        "audio/mpeg"
    } else if matches!(infer_kind(declared), "audio" | "video")
        || matches!(declared, "text/plain" | "application/pdf")
    {
        declared
    } else {
        "application/octet-stream"
    };
    if kind != "file" && kind != infer_kind(mime) {
        return Err(AppError::bad_request("远程文件与请求的媒体类型不一致"));
    }
    Ok(mime.to_owned())
}

async fn download(s: &AppState, id: &str, input: &Remote) -> Result<Upload, ApiError> {
    let mut policy = OutboundPolicy::from_env();
    // 多账号部署不向普通用户开放任意内网读取，运维可通过明确的主机白名单授权。
    if s.security.require_auth {
        policy.allow_private_upstreams = false;
    }
    let client = SafeHttpClient::new(policy).map_err(|_| invalid())?;
    let mut response = client
        .send_json(reqwest::Method::GET, &input.url, HeaderMap::new(), None)
        .await
        .map_err(|err| match err {
            ProviderClientError::Outbound(_) | ProviderClientError::InvalidRedirect => invalid(),
            _ => transfer_failed(),
        })?;
    if response.status() != reqwest::StatusCode::OK
        || response.headers().contains_key(header::CONTENT_RANGE)
    {
        return Err(transfer_failed().into());
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_UPLOAD_BYTES as u64)
    {
        return Err(too_large().into());
    }
    let declared = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    // 只暂存识别类型所需的响应头部，后续内容分块落盘，不能只信任 Content-Length。
    let mut prefix = Vec::with_capacity(512);
    while prefix.len() < 512 {
        let Some(chunk) = response.chunk().await.map_err(|_| transfer_failed())? else {
            break;
        };
        if prefix.len().saturating_add(chunk.len()) > MAX_UPLOAD_BYTES {
            return Err(too_large().into());
        }
        prefix.extend_from_slice(&chunk);
    }
    if prefix.is_empty() {
        return Err(AppError::bad_request("远程资源为空").into());
    }
    let mime = media_type(&prefix, &declared, &input.kind)?;
    let mut writer = s
        .storage
        .begin_stream_write(&s.workspace_id, id, None, Some(&mime))
        .await
        .map_err(AppError::internal)?;
    writer
        .write_chunk(&prefix)
        .await
        .map_err(AppError::internal)?;
    let mut bytes = prefix.len();
    while let Some(chunk) = response.chunk().await.map_err(|_| transfer_failed())? {
        bytes = bytes.saturating_add(chunk.len());
        if bytes > MAX_UPLOAD_BYTES {
            return Err(too_large().into());
        }
        writer
            .write_chunk(&chunk)
            .await
            .map_err(AppError::internal)?;
    }
    let (mut width, mut height) = (input.width, input.height);
    if input.kind == "image"
        && (width == 0 || height == 0)
        && let Ok(reader) =
            image::ImageReader::new(std::io::Cursor::new(prefix)).with_guessed_format()
        && let Ok((w, h)) = reader.into_dimensions()
    {
        width = i64::from(w);
        height = i64::from(h);
    }
    let mut stored = writer.finish().await.map_err(AppError::internal)?;
    stored.kind = input.kind.clone();
    Ok(Upload {
        stored,
        width,
        height,
        duration_ms: input.duration_ms,
    })
}

async fn ingest(s: AppState, input: Remote, key: Option<String>) -> Result<ResourceRow, ApiError> {
    let id = Uuid::new_v4().to_string();
    let hash = sha256_hex(&serde_json::to_string(&input).map_err(AppError::internal)?);
    let _owner = upload::lock(&s, key.as_deref().unwrap_or(&id)).await;
    if let Some(key) = key.as_deref()
        && let Some(row) = repo::resource_by_upload_key(s.db.pool(), &s.workspace_id, key).await?
        && let Some(last) = repo::import_hash(s.db.pool(), &s.workspace_id, &row.id).await?
    {
        if hash != last {
            return Err(upload::conflict().into());
        }
        if upload::present(&s, &row).await? {
            return Ok(row);
        }
    }
    let _transfer = beeftv_tasks::delivery::download_permit().await;
    let upload = tokio::time::timeout(Duration::from_secs(90), download(&s, &id, &input))
        .await
        .map_err(|_| AppError::new(504, "远程资源下载超时"))??;
    upload::commit(
        &s,
        upload,
        &id,
        key.as_deref(),
        repo::UploadSource::Import(&hash),
    )
    .await
}

pub(super) async fn from_url(
    State(s): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> ApiResult<Value> {
    let key = upload::identity(&headers, "")?;
    let raw = to_bytes(request.into_body(), 32 << 10)
        .await
        .map_err(|_| invalid())?;
    let mut input: Remote =
        serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("远程导入参数无效"))?;
    let mut parsed = Url::parse(input.url.trim()).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid().into());
    }
    parsed.set_fragment(None);
    input.url = parsed.into();
    if !matches!(input.kind.as_str(), "image" | "video" | "audio" | "file")
        || input.width < 0
        || input.height < 0
        || input.duration_ms < 0
    {
        return Err(AppError::bad_request("媒体类型、尺寸或时长无效").into());
    }
    let resource = beeftv_tasks::diagnostics::child(ingest(s, input, key))
        .await
        .map_err(AppError::internal)??;
    Ok(ok(json!({"resource":resource})))
}
