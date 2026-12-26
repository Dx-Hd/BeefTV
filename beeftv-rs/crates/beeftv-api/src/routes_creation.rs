//! 个人独立创作会话及执行入口。用户身份只取自已验证工作区。
mod runs;
use crate::{ApiResult, AppState, ok};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{get, post},
};
use beeftv_db::{DbError, repo_creation::conversations as chat};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Save {
    expected_revision: i64,
    document: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    #[serde(default)]
    expected_revision: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Import {
    operation_id: String,
    #[serde(default)]
    hash: String,
    document: Value,
}

async fn list(State(s): State<AppState>) -> ApiResult<Value> {
    Ok(ok(chat::list(s.db.pool(), &s.workspace_id).await?))
}
async fn read(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(ok(chat::get(s.db.pool(), &s.workspace_id, &id).await?))
}
async fn put(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<Save>,
) -> ApiResult<Value> {
    Ok(ok(chat::save(
        s.db.pool(),
        &s.workspace_id,
        &id,
        req.expected_revision,
        Some(req.document),
    )
    .await?))
}
async fn remove(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Version>,
) -> ApiResult<Value> {
    Ok(ok(chat::save(
        s.db.pool(),
        &s.workspace_id,
        &id,
        q.expected_revision,
        None,
    )
    .await?))
}
async fn import(State(s): State<AppState>, Json(req): Json<Import>) -> ApiResult<Value> {
    Ok(ok(chat::import(
        s.db.pool(),
        &s.workspace_id,
        &req.operation_id,
        &req.hash,
        req.document,
    )
    .await?))
}
pub(crate) async fn attach(s: &AppState, op: String, params: &Value) -> ApiResult<Value> {
    let receipt = chat::attach(s.db.pool(), &s.workspace_id, &op, params, |task, index| {
        let result: Value = serde_json::from_str(&task.result_json).unwrap_or_default();
        let out = crate::routes_task_bind::resolve_task_output(&result, task, index);
        let content = match out.media_type.as_str() {
            "text" => out.content,
            "image" => "图片已生成".into(),
            "video" => "视频已生成".into(),
            "audio" => "音频已生成".into(),
            _ => return Err(DbError::Invalid("无法读取该任务产物".into())),
        };
        Ok(chat::Delivery {
            kind: out.media_type,
            content,
            resource_id: out.resource_id,
        })
    })
    .await?;
    Ok(ok(receipt))
}

pub fn routes() -> Router<AppState> {
    runs::routes()
        .route("/creation-conversations", get(list))
        .route("/creation-conversations/import", post(import))
        .route(
            "/creation-conversations/{id}",
            get(read).put(put).delete(remove),
        )
        .layer(DefaultBodyLimit::max(5 << 20))
}
