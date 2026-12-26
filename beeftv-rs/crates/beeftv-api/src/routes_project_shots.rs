//! 项目镜头的写入沿用当前工作区身份。详情和章节工作区共用同一个镜头读模型。
use crate::{ApiError, ApiResult, AppState, ok};
use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    routing::{delete, post, put},
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::repo_project_shots::{self as shots, ReplaceError};
use serde::de::DeserializeOwned;
use serde_json::Value;

async fn decode<T: DeserializeOwned>(request: Request, limit: usize) -> Result<T, AppError> {
    let bytes = to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| AppError::new(413, "镜头请求内容超过上限"))?;
    serde_json::from_slice(&bytes).map_err(|_| AppError::bad_request("镜头请求字段或格式无效"))
}

async fn save(
    State(s): State<AppState>,
    Path(project): Path<String>,
    request: Request,
) -> ApiResult<Value> {
    let item = decode::<shots::CreateShot>(request, 256 << 10).await?;
    Ok(ok(shots::save(
        s.db.pool(),
        &s.workspace_id,
        &project,
        item,
    )
    .await?))
}

async fn revise(
    State(s): State<AppState>,
    Path((project, shot)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Value> {
    let revision = decode::<shots::RevisionInput>(request, 256 << 10).await?;
    Ok(ok(shots::revise(
        s.db.pool(),
        &s.workspace_id,
        &project,
        &shot,
        revision,
    )
    .await?))
}

async fn remove(
    State(s): State<AppState>,
    Path((project, shot)): Path<(String, String)>,
) -> ApiResult<Value> {
    Ok(ok(shots::delete(
        s.db.pool(),
        &s.workspace_id,
        &project,
        &shot,
    )
    .await?))
}

async fn link(
    State(s): State<AppState>,
    Path((project, shot)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Value> {
    let asset = decode::<shots::Link>(request, 64 << 10).await?;
    Ok(ok(shots::link(
        s.db.pool(),
        &s.workspace_id,
        &project,
        &shot,
        asset,
    )
    .await?))
}

async fn unlink(
    State(s): State<AppState>,
    Path((project, shot, reference)): Path<(String, String, String)>,
) -> ApiResult<Value> {
    Ok(ok(shots::unlink(
        s.db.pool(),
        &s.workspace_id,
        &project,
        &shot,
        &reference,
    )
    .await?))
}

fn conflict(error: ReplaceError) -> ApiError {
    let reason = match error {
        ReplaceError::Db(err) => return err.into(),
        ReplaceError::ShotsChanged => "project_unit_shots_changed",
        ReplaceError::ProjectChanged => "project_revision_conflict",
    };
    AppError::conflict(error.to_string())
        .with_reason(ErrorReason::Custom(reason.into()))
        .into()
}

async fn replace(
    State(s): State<AppState>,
    Path((project, unit)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Value> {
    let input = decode::<shots::Replace>(request, 2 << 20).await?;
    Ok(ok(shots::replace(
        s.db.pool(),
        &s.workspace_id,
        &project,
        &unit,
        input,
    )
    .await
    .map_err(conflict)?))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/projects/{id}/shots", post(save))
        .route("/projects/{id}/units/{unit_id}/shots", put(replace))
        .route("/projects/{id}/shots/{shot_id}/revisions", post(revise))
        .route("/projects/{id}/shots/{shot_id}", delete(remove))
        .route("/projects/{id}/shots/{shot_id}/assets", post(link))
        .route(
            "/projects/{id}/shots/{shot_id}/assets/{reference_id}",
            delete(unlink),
        )
}
