//! 团队文件与素材。文件标识可以重试，素材单独登记、按文档版本修改。
pub(crate) mod playback_access;

use crate::{
    ApiError, ApiResult, AppState, ok,
    routes_resources::{self, MAX_UPLOAD_BYTES, read_upload},
    routes_team_workspace::team_scope,
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::Response,
    routing::{get, post},
};
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::{models::ResourceRow, repo, repo_team_media};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

fn media_view(item: &ResourceRow) -> Value {
    json!({
        "id": item.id, "kind": item.kind, "status": item.status, "mimeType": item.mime_type,
        "size": item.size, "width": item.width, "height": item.height,
        "etag":item.etag,"updatedAt":item.updated_at,"playbackStatus":item.playback_status,
        "durationMs": item.duration_ms, "createdAt": item.created_at,
    })
}

async fn list_media(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Vec<Value>> {
    let state = team_scope(&state, &headers, false).await?;
    let rows = repo_team_media::media(state.db.pool(), &state.workspace_id).await?;
    Ok(ok(rows.iter().map(media_view).collect()))
}

async fn owned_resource(state: &AppState, id: &str) -> Result<ResourceRow, ApiError> {
    repo::get_resource(state.db.pool(), &state.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("团队文件不存在").into())
}

async fn get_media(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    let row = owned_resource(&state, &id).await?;
    let row = routes_resources::playback::recover(&state, row).await?;
    Ok(ok(media_view(&row)))
}

async fn upload_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let key = headers
        .get("x-idempotency-key")
        .and_then(|s| s.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .ok_or_else(|| AppError::bad_request("缺少有效的上传编号"))?;
    let digest = sha256_hex(&format!("team-upload:{}:{key}", state.workspace_id));
    let id = &digest[..36];
    // 同一次操作的数据库 ID 固定，物理文件每次独立暂存，并发重试不能覆盖已提交的对象。
    let object_id = Uuid::new_v4().to_string();
    let upload = read_upload(&state, multipart, &object_id, true).await?;
    let etag = upload.stored.etag.clone();
    let kind = upload.stored.kind.clone();
    let item = match repo::get_resource(state.db.pool(), &state.workspace_id, id).await {
        Ok(None) => match upload.persist(&state, id).await {
            Ok(row) => row,
            Err(error) => {
                // 并发重试可能恰好在查询与插入之间提交。只认同一团队、同一内容的成功回执。
                repo::get_resource(state.db.pool(), &state.workspace_id, id)
                    .await?
                    .ok_or(error)?
            }
        },
        existing => {
            state
                .storage
                .delete_object(&upload.stored.object_key)
                .await
                .map_err(AppError::internal)?;
            existing?.ok_or_else(|| AppError::not_found("团队文件不存在"))?
        }
    };
    if item.kind != kind || item.etag != etag || item.status != "ready" {
        return Err(AppError::conflict("上传编号已用于其他文件，请重新选择文件").into());
    }
    Ok(ok(media_view(&item)))
}

async fn thumbnail(
    State(s): State<AppState>,
    id: Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let team = team_scope(&s, &headers, false).await?;
    routes_resources::thumbnail(State(team), id, headers).await
}

async fn playback(
    State(s): State<AppState>,
    id: Path<String>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let team = team_scope(&s, &headers, false).await?;
    let row = routes_resources::playback::begin(&team, &id, false).await?;
    Ok(ok(json!({"resource":media_view(&row)})))
}

async fn read_media(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<routes_resources::ResourceContentQuery>,
    access: Option<axum::Extension<playback_access::Access>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let state = match access {
        Some(axum::Extension(pass)) if pass.resource == id => AppState {
            workspace_id: pass.team,
            ..state
        },
        Some(_) => return Err(AppError::unauthorized("播放授权无效").into()),
        None => team_scope(&state, &headers, false).await?,
    };
    let mut response = routes_resources::serve_variant(
        &state,
        &id,
        &headers,
        true,
        query.variant.as_deref() == Some("playback"),
    )
    .await?;
    let has_media = response.status().is_success();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    if !has_media {
        return Ok(response);
    }
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif" | "video/mp4"
        | "video/webm" | "video/quicktime" | "audio/mpeg" | "audio/mp4" | "audio/ogg"
        | "audio/wav" | "audio/x-wav" | "audio/aac" | "audio/flac" | "audio/x-flac"
        | "audio/webm" => {}
        "audio/wave" | "audio/vnd.wave" => {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
        }
        _ => {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            headers.insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment"),
            );
        }
    }
    Ok(response)
}

fn asset_view(raw: &str) -> Result<Value, AppError> {
    let mut doc: Map<String, Value> = serde_json::from_str(raw).map_err(AppError::internal)?;
    doc.insert("teamRevision".into(), json!(sha256_hex(raw)));
    Ok(Value::Object(doc))
}

async fn list_assets(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Vec<Value>> {
    let state = team_scope(&state, &headers, false).await?;
    let rows = repo_team_media::assets(state.db.pool(), &state.workspace_id).await?;
    Ok(ok(rows
        .iter()
        .map(|raw| asset_view(raw))
        .collect::<Result<_, _>>()?))
}

async fn asset_payload(state: &AppState, id: &str) -> Result<String, ApiError> {
    let asset = repo::get_asset(state.db.pool(), &state.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("团队素材不存在"))?;
    Ok(asset.payload_json)
}

async fn get_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    Ok(ok(asset_view(&asset_payload(&state, &id).await?)?))
}

fn valid_title(title: &str) -> Result<&str, AppError> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 120 {
        return Err(AppError::bad_request("素材名称需为 1 至 120 个字符"));
    }
    Ok(title)
}

fn validate_content(content: &str) -> Result<(), AppError> {
    if content.trim().is_empty() || content.chars().count() > 50_000 {
        return Err(AppError::bad_request("文本素材需为 1 至 50000 个字符"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct CreateAssetRequest {
    document: AssetInput,
}

#[derive(Deserialize)]
struct AssetInput {
    id: String,
    kind: String,
    title: String,
    #[serde(default)]
    tags: Vec<String>,
    data: Value,
}

async fn create_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateAssetRequest>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let doc = req.document;
    let id = doc.id.trim();
    if id.is_empty()
        || id.chars().count() > 80
        || id.contains('/')
        || id.chars().any(char::is_control)
    {
        return Err(AppError::bad_request("无效的素材 ID").into());
    }
    let title = valid_title(&doc.title)?;
    let kind = doc.kind.as_str();
    let (data, cover, resource_id) = match kind {
        "text" => {
            let content = doc.data["content"].as_str().unwrap_or_default();
            validate_content(content)?;
            (json!({ "content": content }), String::new(), None)
        }
        "image" | "video" | "audio" => {
            let rid = doc.data["storageKey"]
                .as_str()
                .and_then(|v| v.strip_prefix("resource:"))
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| AppError::bad_request("素材缺少团队文件引用"))?;
            let resource = owned_resource(&state, rid).await?;
            if resource.kind != kind || resource.status != "ready" {
                return Err(AppError::bad_request("团队文件类型不符或尚未就绪").into());
            }
            let url = format!("/api/team/resources/{rid}/file");
            let mut data = json!({
                "storageKey": format!("resource:{rid}"), "width": resource.width,
                "height": resource.height, "durationMs": resource.duration_ms,
                "bytes": resource.size, "mimeType": resource.mime_type
            });
            let cover = if kind == "image" {
                data["dataUrl"] = json!(url);
                url
            } else {
                String::new()
            };
            (data, cover, Some(rid))
        }
        _ => return Err(AppError::bad_request("不支持的团队素材类型").into()),
    };
    let now = Utc::now().to_rfc3339();
    let payload = json!({
        "id": id, "kind": kind, "title": title, "coverUrl": cover, "tags": doc.tags,
        "data": data, "createdAt": now, "updatedAt": now,
    })
    .to_string();
    repo_team_media::insert_asset(
        state.db.pool(),
        &state.workspace_id,
        id,
        kind,
        title,
        &payload,
        resource_id,
    )
    .await?;
    Ok(ok(asset_view(&payload)?))
}

#[derive(Deserialize)]
struct EditAssetRequest {
    revision: String,
    title: String,
    content: Option<String>,
}

async fn edit_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<EditAssetRequest>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let title = valid_title(&req.title)?;
    let previous = asset_payload(&state, &id).await?;
    if req.revision.len() != 64 {
        return Err(AppError::bad_request("无效的素材版本").into());
    }
    if sha256_hex(&previous) != req.revision {
        return Err(AppError::conflict("素材已被其他成员修改，请重新打开").into());
    }
    let mut doc: Map<String, Value> =
        serde_json::from_str(&previous).map_err(AppError::internal)?;
    let is_text = doc.get("kind").and_then(Value::as_str) == Some("text");
    if is_text != req.content.is_some() {
        return Err(AppError::bad_request("素材类型与编辑内容不一致").into());
    }
    if let Some(content) = req.content {
        validate_content(&content)?;
        let data = doc
            .get_mut("data")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| AppError::bad_request("素材内容格式无效"))?;
        data.insert("content".into(), json!(content));
    }
    doc.insert("title".into(), json!(title));
    doc.insert("updatedAt".into(), json!(Utc::now().to_rfc3339()));
    let payload = Value::Object(doc).to_string();
    repo_team_media::edit_asset(
        state.db.pool(),
        &state.workspace_id,
        &id,
        &previous,
        title,
        &payload,
    )
    .await?;
    Ok(ok(asset_view(&payload)?))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/team/resources",
            get(list_media)
                .post(upload_media)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES + 1024 * 1024)),
        )
        .route("/team/resources/{id}", get(get_media))
        .route("/team/resources/{id}/file", get(read_media))
        .route("/team/resources/{id}/thumbnail", get(thumbnail))
        .route("/team/resources/{id}/playback", post(playback))
        .route(
            "/team/resources/{id}/playback-access",
            post(playback_access::issue),
        )
        .route("/team/assets", get(list_assets).post(create_asset))
        .route("/team/assets/{id}", get(get_asset).patch(edit_asset))
}
