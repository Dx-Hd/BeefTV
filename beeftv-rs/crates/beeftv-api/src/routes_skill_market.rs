//! 个人技能市场。目录可直接读取，授权、云端投稿和本地来源都按工作区隔离。
use crate::{ApiError, AppState, ok};
use axum::{
    extract::{Request, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};
use beeftv_core::{ApiEnvelope, AppError, ErrorReason};
use beeftv_db::{
    DbError, repo_skill_context as context, repo_skill_market as db, repo_skills as skills,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    time::Duration,
};
use tokio::sync::{Mutex, MutexGuard};
mod authorization;
mod discovery;
mod legacy;
mod package;
mod plans;
mod public;
mod publishing;
mod transport;
pub(crate) use discovery::operation;
pub(crate) use publishing::status;

fn supported(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("beeftv.canvas" | "model.image" | "model.video" | "model.audio")
    )
}

#[derive(Debug)]
struct Failure {
    error: Box<AppError>,
    retry: Option<HeaderValue>,
}
impl std::ops::Deref for Failure {
    type Target = AppError;
    fn deref(&self) -> &AppError {
        &self.error
    }
}
impl From<AppError> for Failure {
    fn from(error: AppError) -> Self {
        Self {
            error: Box::new(error),
            retry: None,
        }
    }
}
impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        e.0.into()
    }
}
impl From<DbError> for Failure {
    fn from(e: DbError) -> Self {
        ApiError::from(e).into()
    }
}
impl From<context::Error> for Failure {
    fn from(e: context::Error) -> Self {
        beeftv_agent::skill_context::error(e).into()
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let mut resp = ApiError(*self.error).into_response();
        if let Some(retry) = self.retry {
            resp.headers_mut().insert(header::RETRY_AFTER, retry);
        }
        resp
    }
}
type Result<T> = std::result::Result<T, Failure>;
type Reply = Result<axum::Json<ApiEnvelope<Value>>>;

fn err(status: u16, reason: &str, msg: &str) -> Failure {
    AppError::new(status, msg)
        .with_reason(ErrorReason::Custom(reason.into()))
        .into()
}
fn invalid() -> Failure {
    err(400, "invalid_market_query", "技能市场请求参数无效")
}
fn unavailable() -> Failure {
    err(503, "market_unavailable", "技能市场暂时无法连接")
}
fn integrity() -> Failure {
    err(502, "file_integrity", "技能市场返回的数据与指定版本不一致")
}
fn conflict(message: &str) -> Failure {
    err(409, "market_draft_changed", message)
}
fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes.as_ref()))
}
fn valid_id(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !s.contains("..")
}
async fn payload<T: serde::de::DeserializeOwned>(req: Request, limit: usize) -> Result<T> {
    let raw = axum::body::to_bytes(req.into_body(), limit)
        .await
        .map_err(|_| invalid())?;
    if !beeftv_providers::client::validate_json_keys(&raw) {
        return Err(invalid());
    }
    serde_json::from_slice(&raw).map_err(|_| invalid())
}

// 操作锁只保存固定数量的锁槽，不持有账号、授权或文件路径；跨进程再靠持久化版本和上游操作号防重。
async fn writing(s: &AppState) -> Result<MutexGuard<'static, ()>> {
    if s.workspace_id.trim().is_empty() {
        return Err(AppError::forbidden("请先选择个人工作区").into());
    }
    static LOCKS: [Mutex<()>; 64] = [const { Mutex::const_new(()) }; 64];
    let mut hash = DefaultHasher::new();
    (s.db.data_dir(), &s.workspace_id).hash(&mut hash);
    Ok(LOCKS[hash.finish() as usize % LOCKS.len()].lock().await)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/skills/market/search", get(discovery::search))
        .route("/skills/market/public", get(public::search))
        .route(
            "/skills/market/public/about",
            axum::routing::post(public::about),
        )
        .route(
            "/skills/market/authorization",
            get(authorization::status).delete(authorization::revoke),
        )
        .route(
            "/skills/market/authorization/start",
            axum::routing::post(authorization::start),
        )
        .route(
            "/skills/market/submissions",
            get(authorization::submissions),
        )
        .route("/skills/market/catalog", get(discovery::catalog))
        .route(
            "/skills/market/releases/{id}/{release}",
            get(discovery::detail),
        )
        .route(
            "/skills/market/releases/{id}/{release}/file",
            get(discovery::file),
        )
        .route(
            "/skills/market/install",
            axum::routing::post(discovery::install),
        )
        .route("/skills/market/fork", axum::routing::post(discovery::fork))
        .route(
            "/skills/market/publish-plans",
            get(list_plans).post(plans::prepare),
        )
        .route("/skills/market/publish-plans/{id}", get(plans::detail))
        .route(
            "/skills/market/publish-plans/{id}/upload",
            axum::routing::post(publishing::upload),
        )
        .route(
            "/skills/market/publish-plans/{id}/refresh",
            axum::routing::post(publishing::refresh),
        )
        .route(
            "/skills/market/publish-plans/{id}/submit",
            axum::routing::post(publishing::submit),
        )
}

async fn list_plans(State(s): State<AppState>) -> Reply {
    legacy::plans(&s).await?;
    let plans = db::list(&s.db, &s.workspace_id).await?;
    Ok(ok(json!({"items":plans})))
}
