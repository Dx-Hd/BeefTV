#[allow(dead_code)]
mod support;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::Value;
use support::request;
use tower::ServiceExt;

async fn fixture() -> (Router, AppState) {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let workspace_id = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
    let plugin_registry = PluginRegistry::with_builtins();
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        1,
    );
    let agent = AgentRuntime::new(WorkspaceOps::new(
        db.clone(),
        workspace_id.clone(),
        Some(worker.clone()),
    ));
    let s = AppState {
        db,
        workspace_id,
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig {
            require_auth: true,
            ..Default::default()
        },
        rate_limiter: RateLimiter::new(),
    };
    (build_router(s.clone()), s)
}
async fn get(r: &Router, path: &str, code: u16) -> Value {
    let (status, v) = request(r, Method::GET, path, "", None).await;
    assert_eq!(status.as_u16(), code, "{path} {v}");
    assert_eq!(v["code"] == 0, code == 200);
    v["data"].clone()
}

#[tokio::test]
async fn health_distinguishes_live_started_draining_and_unavailable_storage() {
    let (r, s) = fixture().await;
    assert_eq!(get(&r, "/api/health/live", 200).await["runtime"], "rust");
    assert_eq!(get(&r, "/api/health/startup", 200).await["started"], true);
    assert_eq!(get(&r, "/api/health", 200).await["ready"], true);
    assert_eq!(
        get(&r, "/api/system/version", 200).await["schema"]["ready"],
        true
    );
    get(&r, "/api/system/status", 401).await;
    sqlx::query("UPDATE rs_schema_migrations SET version=9999")
        .execute(s.db.pool())
        .await
        .unwrap();
    let failed = get(&r, "/api/health/ready", 503).await;
    assert_eq!(failed["checks"]["schema"], false);
    assert_eq!(failed["checks"]["database"], true);
    get(&r, "/api/health/live", 200).await;
    s.worker.shutdown();
    let stopping = get(&r, "/api/health", 503).await;
    assert_eq!(stopping["draining"], true);
    assert_eq!(stopping["checks"]["worker"], false);
    s.db.pool().close().await;
    let unavailable = get(&r, "/api/health/ready", 503).await;
    assert_eq!(unavailable["checks"]["database"], false);
    get(&r, "/api/health/live", 200).await;
}

#[tokio::test]
async fn openapi_identifies_mounted_methods_dynamic_paths_and_nested_routers() {
    let (r, s) = fixture().await;
    let response = r
        .clone()
        .oneshot(
            Request::get("/api/openapi.yaml")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let bytes = to_bytes(response.into_body(), 2 << 20).await.unwrap();
    let doc: Value = serde_yaml_ng::from_slice(&bytes).unwrap();
    let paths = &doc["paths"];
    for (path, method) in [
        ("/health/live", "get"),
        ("/system/version", "get"),
        ("/health/ready", "get"),
        ("/system-config/workspace/model-config", "get"),
        ("/style-profiles/{id}/favorite", "patch"),
        ("/resources/storage-usage", "get"),
        ("/settings/prompt-templates/{operation}", "delete"),
        ("/team/art-critique/apply", "post"),
        ("/creation-runs/{id}/release", "post"),
        ("/beeftv/connection/topup/checkout", "post"),
        ("/diagnostics/export", "post"),
    ] {
        assert!(paths[path][method].is_object(), "missing {method} {path}");
    }
    assert!(paths["/health/live"]["post"].is_null());
    assert_eq!(
        paths["/health/live"]["get"]["security"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(
        paths
            .as_object()
            .unwrap()
            .keys()
            .any(|k| k.starts_with("/team/assistant/"))
    );
    assert!(
        paths
            .as_object()
            .unwrap()
            .keys()
            .all(|k| !k.starts_with("/agent/") && !k.contains("{*"))
    );
    assert!(paths["/system-config/resources/storage-usage"].is_null());
    s.worker.shutdown();
}
