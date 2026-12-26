//! 存活检查不访问数据库。就绪检查与正式请求使用同一工作区、worker 和存储。
use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use beeftv_domain::diagnostics;
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) fn build() -> Value {
    json!({"runtime":"rust","version":env!("CARGO_PKG_VERSION"),
        "commit":option_env!("BEEFTV_BUILD_COMMIT").unwrap_or("unknown"),
        "buildTime":option_env!("BEEFTV_BUILD_TIME").unwrap_or("unknown")})
}

async fn live() -> ApiResult<Value> {
    Ok(ok(json!({"status":"ok","runtime":"rust","build":build()})))
}

async fn schema(s: &AppState) -> Value {
    if let Ok(Ok(m)) = tokio::time::timeout(Duration::from_secs(2), s.db.migration_report()).await {
        json!({"current":m.current,"expected":m.expected,"kind":m.kind,"ready":m.runtime_ready(),
            "goReady":m.ready,"rustVersion":m.rust_version})
    } else {
        json!({"ready":false})
    }
}

async fn version(State(s): State<AppState>) -> ApiResult<Value> {
    Ok(ok(json!({"build":build(),"schema":schema(&s).await})))
}

async fn report(s: AppState, startup: bool) -> Response {
    // 对外监听发生在启动迁移和工作区装配完成之后。停机排空时保留存活响应。
    let started = !s.workspace_id.trim().is_empty();
    let database = tokio::time::timeout(Duration::from_millis(850), s.db.can_query())
        .await
        .unwrap_or(false);
    let (schema, storage) = tokio::join!(schema(&s), diagnostics::probe_storage(&s.db, false));
    let worker = s.worker.is_running();
    let draining = s.worker.is_draining();
    let runtime = worker && storage.data && storage.storage && storage.temporary;
    let ready = started && !draining && runtime && database && schema["ready"] == true;
    let status = if draining {
        "draining"
    } else if !started {
        "starting"
    } else if ready {
        "ok"
    } else {
        "unhealthy"
    };
    let data = json!({"status":status,"runtime":"rust","ready":ready,"started":started,"draining":draining,
        "build":build(),"schema":schema,"activeWorkerTasks":s.worker.active_tasks(),
        "checks":{"database":database,"worker":worker,"runtime":runtime,"schema":schema["ready"],
            "data":storage.data,"storage":storage.storage,"temporary":storage.temporary}});
    if ready || (startup && started) {
        return ok(data).into_response();
    }
    let (reason, msg) = if started {
        ("not_ready", "服务暂未就绪")
    } else {
        ("starting", "服务仍在启动")
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"code":503,"data":data,"reason":reason,"msg":msg})),
    )
        .into_response()
}

async fn ready(State(s): State<AppState>) -> Response {
    report(s, false).await
}
async fn startup(State(s): State<AppState>) -> Response {
    report(s, true).await
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/health/live", get(live))
        .route("/health/startup", get(startup))
        .route("/health/ready", get(ready))
        .route("/health", get(ready))
        .route("/system/version", get(version))
}
