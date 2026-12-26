//! 团队工作流分步确认、团队转写与时间线计划。所有付费执行共用团队计费入口。

mod graph;
mod runs;
mod speech;
mod timeline;

use crate::{
    ApiError, ApiResult, AppState, ok, routes_team_workspace::resolve_active_team_and_member,
    team_generation,
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::{AppError, ErrorReason, password::sha256_hex};
use beeftv_db::{
    models::{CanvasProjectRow, TeamMemberRow},
    repo, repo_team_workflows as journal,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn identifier(value: &Value, limit: usize) -> Result<&str, AppError> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty() && s.trim() == *s && s.len() <= limit && !s.chars().any(char::is_control)
        })
        .ok_or_else(|| AppError::bad_request("缺少有效的团队操作标识"))
}
fn revision(value: &Value) -> Result<i64, AppError> {
    value
        .as_i64()
        .filter(|n| (1..9_007_199_254_740_991).contains(n))
        .ok_or_else(|| AppError::bad_request("请提供有效版本号"))
}
async fn member(state: &AppState, headers: &HeaderMap, write: bool) -> Result<TeamMemberRow, AppError> {
    if headers.get_all("authorization").iter().count() != 1 {
        return Err(AppError::unauthorized("需要团队成员会话"));
    }
    let (_, member) = resolve_active_team_and_member(state, headers).await?;
    if !member.active
        || !(matches!(member.role.as_str(), "owner" | "admin" | "editor" | "member")
            || (member.role == "viewer" && !write))
    {
        return Err(AppError::forbidden("当前成员无权执行该操作"));
    }
    Ok(member)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/team/canvas-workflows/{id}/runs",
            get(runs::history).post(runs::start),
        )
        .route("/team/canvas-workflow-runs", get(runs::find))
        .route("/team/canvas-workflow-runs/{id}", get(runs::read))
        .route("/team/canvas-workflow-runs/{id}/quote", get(runs::quote))
        .route("/team/canvas-workflow-runs/{id}/confirm", post(runs::confirm))
        .route("/team/canvas-workflow-runs/{id}/next", post(runs::next))
        .route("/team/canvas-workflow-runs/{id}/retry-step", post(runs::retry))
        .route(
            "/team/canvas-workflow-runs/{id}/recover-delivery",
            post(runs::recover),
        )
        .route("/team/canvas-workflow-runs/{id}/cancel", post(runs::cancel))
        .route("/team/canvases/{id}/transcriptions", post(speech::local))
        .route(
            "/team/canvases/{id}/transcriptions/{operationId}",
            get(speech::local_status),
        )
        .route("/team/canvases/{id}/transcription-quotes", post(speech::quote))
        .route("/team/canvases/{id}/cloud-transcriptions", post(speech::confirm))
        .route(
            "/team/canvases/{id}/cloud-transcriptions/{operationId}",
            get(speech::cloud_status),
        )
        .layer(DefaultBodyLimit::max(16 << 10))
        .route(
            "/team/timeline/render-plan",
            post(timeline::plan).layer(DefaultBodyLimit::max(64 << 20)),
        )
}
