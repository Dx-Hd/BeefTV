//! 只有自托管站点管理员可以启用素材同步。浏览器不能指定控制面地址或任意素材来源。
use crate::{ApiError, ApiResult, AppState, access::Account, ok};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_tasks::worker::ark::{Host, Update};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;

fn site(s: &AppState) -> Result<&Host, AppError> {
    if s.security.require_auth
        && let Some(host) = s.worker.ark_host()
    {
        return Ok(host);
    }
    Err(AppError::forbidden(
        "仅启用账号保护的自托管站点支持方舟素材同步",
    ))
}
fn account(actor: Option<Extension<Account>>, admin: bool) -> Result<Account, AppError> {
    let Some(Extension(actor)) = actor else {
        return Err(AppError::unauthorized("请先登录"));
    };
    if actor.id.is_empty() || (admin && !actor.is_admin) {
        return Err(AppError::forbidden("仅管理员可管理方舟素材库"));
    }
    Ok(actor)
}
async fn load(State(s): State<AppState>, actor: Option<Extension<Account>>) -> ApiResult<Value> {
    let site = site(&s)?;
    account(actor, true)?;
    Ok(ok(json!({"setting":site.public_settings().await?})))
}
async fn save(
    State(s): State<AppState>,
    actor: Option<Extension<Account>>,
    Json(req): Json<Update>,
) -> ApiResult<Value> {
    let site = site(&s)?;
    let actor = account(actor, true)?;
    Ok(ok(
        json!({"setting":site.update_settings(&actor.id,req).await?}),
    ))
}
async fn sync(
    State(s): State<AppState>,
    actor: Option<Extension<Account>>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let site = site(&s)?;
    let actor = account(actor, false)?;
    let synced = site.sync_resource(&s.workspace_id, &actor.id, &id).await?;
    Ok(ok(json!({"sync":synced})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    ticket: String,
}
async fn source(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Ticket>,
) -> Result<Response, ApiError> {
    let (file, mime, size) = site(&s)?.source(&id, &q.ticket).await?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'".into(),
            ),
            (header::CONTENT_DISPOSITION, "attachment".into()),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/settings/ark-private-assets", get(load).put(save))
        .route("/resources/{id}/ark-private-asset", post(sync))
        .route("/resources/{id}/ark-source", get(source))
}
