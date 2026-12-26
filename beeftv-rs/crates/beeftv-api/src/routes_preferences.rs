//! 编辑个人偏好时只使用网关选出的工作区，不接受可指定的 userId。
mod styles;
use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, State},
    routing::{get, patch},
};
use beeftv_db::repo_prompts;
use serde_json::{Value, json};

async fn list_prompts(State(s): State<AppState>) -> ApiResult<Value> {
    Ok(ok(repo_prompts::list(s.db.pool(), &s.workspace_id).await?))
}
async fn change_prompt(
    State(s): State<AppState>,
    Path(op): Path<String>,
    Json(changes): Json<repo_prompts::Update>,
) -> ApiResult<Value> {
    Ok(ok(repo_prompts::save(
        s.db.pool(),
        &s.workspace_id,
        &op,
        changes,
    )
    .await?))
}
async fn reset_prompt(State(s): State<AppState>, Path(op): Path<String>) -> ApiResult<Value> {
    repo_prompts::reset(s.db.pool(), &s.workspace_id, &op).await?;
    Ok(ok(json!({"ok":true})))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/settings/prompt-templates", get(list_prompts))
        .route(
            "/settings/prompt-templates/{operation}",
            patch(change_prompt).delete(reset_prompt),
        )
        .layer(DefaultBodyLimit::max(64 << 10))
        .merge(styles::routes())
}
