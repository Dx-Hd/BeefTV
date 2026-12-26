//! 个人技能的持有状态、受校验的版本包及来源同步。
mod github;
mod metadata;
pub(crate) use github::start_sync;
mod archive;
mod files;
mod plugins;
mod write;
pub(crate) use plugins::{SkillSync, refresh_plugins, sync_plugins, validate_plugin};

use crate::{ApiResult, AppState, ok};
use axum::{
    extract::{Path, Query, State},
    http::Method,
    routing::{get, post},
};
use beeftv_agent::skill_context::error;
use beeftv_core::AppError;
use beeftv_db::{repo_skill_context::package, repo_skills as skills};
use serde_json::{Value, json};

use package::MAX_FILES;
pub(crate) async fn market_archive(bytes: Vec<u8>) -> Result<skills::Files, AppError> {
    tokio::task::spawn_blocking(move || {
        let invalid = || AppError::conflict("市场技能包文件清单不符");
        let files = zip::ZipArchive::new(std::io::Cursor::new(&bytes))
            .map_err(|_| invalid())?
            .file_names()
            .filter(|n| !n.ends_with('/'))
            .count();
        let data = archive::unpack(bytes, "", None)?;
        if files != data.len() {
            return Err(invalid());
        }
        Ok(data)
    })
    .await
    .map_err(AppError::internal)?
}

pub(crate) async fn seed(s: &AppState) -> Result<(), AppError> {
    skills::seed(&s.db, &s.workspace_id).await.map_err(error)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/skills", get(list).post(write::create))
        .route(
            "/skills/install",
            post(write::upload).layer(axum::extract::DefaultBodyLimit::max((201usize) << 20)),
        )
        .route("/skills/install/github", post(github::install))
        .route("/skills/{id}/sync", post(github::sync))
        .route("/skills/added", get(added))
        .route(
            "/skills/{id}",
            get(detail).put(write::update).delete(write::delete),
        )
        .route("/skills/{id}/add", post(activation).delete(activation))
        .route("/skills/{id}/like", post(like).delete(like))
        .route("/skills/{id}/files", get(files::files))
        .route("/skills/{id}/file", get(files::preview))
        .route("/skills/{id}/file/raw", get(files::raw))
        .route("/skills/{id}/bundle", get(files::bundle))
        .route("/skills/{id}/search", get(files::search))
        .route("/skills/market/versions/{id}", get(versions))
        .route("/skills/market/rollback", post(write::rollback))
}
async fn list(State(s): State<AppState>, Query(query): Query<skills::Query>) -> ApiResult<Value> {
    Ok(ok(skills::list(&s.db, &s.workspace_id, query, false)
        .await
        .map_err(error)?))
}
async fn added(State(s): State<AppState>) -> ApiResult<Value> {
    Ok(ok(skills::list(
        &s.db,
        &s.workspace_id,
        skills::Query {
            sort: "updated".into(),
            ..Default::default()
        },
        true,
    )
    .await
    .map_err(error)?))
}
async fn detail(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let skill = skills::get(&s.db, &s.workspace_id, &id)
        .await
        .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
async fn activation(
    State(s): State<AppState>,
    Path(id): Path<String>,
    method: Method,
) -> ApiResult<Value> {
    let skill = skills::set_state(
        &s.db,
        &s.workspace_id,
        &id,
        skills::State::Added(method == Method::POST),
    )
    .await
    .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
async fn like(
    State(s): State<AppState>,
    Path(id): Path<String>,
    method: Method,
) -> ApiResult<Value> {
    let skill = skills::set_state(
        &s.db,
        &s.workspace_id,
        &id,
        skills::State::Liked(method == Method::POST),
    )
    .await
    .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
async fn versions(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(ok(skills::versions(&s.db, &s.workspace_id, &id)
        .await
        .map_err(error)?))
}
