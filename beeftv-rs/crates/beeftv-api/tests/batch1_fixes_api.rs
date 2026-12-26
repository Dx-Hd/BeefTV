use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::Response,
    Router,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    build_router,
    security::{RateLimiter, SecurityConfig},
    AppState,
};
use beeftv_db::{repo, Database, DbConfig};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use chrono::DateTime;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use uuid::Uuid;

async fn setup_app() -> Router {
    let dir = std::env::temp_dir().join(format!("beeftv-batch1-api-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&dir);
    let plugin_registry = PluginRegistry::with_builtins();
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        1,
    );
    let ops = WorkspaceOps::new(db.clone(), ws.id.clone(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);

    build_router(AppState {
        db,
        workspace_id: ws.id,
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    })
}

async fn send_json(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = match body {
        Some(val) => {
            builder = builder.header("content-type", "application/json");
            Body::from(val.to_string())
        }
        None => Body::empty(),
    };
    let resp: Response = app.clone().oneshot(builder.body(req_body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    (status, json)
}

#[tokio::test]
async fn batch1_diagnostics_points_history_dedup_and_sse() {
    let app = setup_app().await;

    // 1. POST /api/diagnostics/environment
    let (st, env_body) = send_json(
        &app,
        Method::POST,
        "/api/diagnostics/environment",
        Some(json!({ "repair": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(env_body["code"], 0);
    let env_data = &env_body["data"];
    assert!(env_data["checkedAt"].as_str().is_some());
    assert!(env_data["os"].as_str().is_some());
    assert!(env_data["arch"].as_str().is_some());
    assert!(env_data["catalog"]["repository"].as_str().is_some());
    assert!(env_data["checks"].as_array().is_some_and(|c| c.len() >= 2));

    // 2. POST /api/points/estimate
    let (st, pts_body) = send_json(
        &app,
        Method::POST,
        "/api/points/estimate",
        Some(json!({
            "targets": [
                { "modelKey": "m1", "kind": "image" },
                { "modelKey": "m2", "kind": "video" }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pts_body["code"], 0);
    let items = pts_body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items[0]["amount"].is_null());
    assert_eq!(pts_body["data"]["summary"]["unknown"], 2);
    assert_eq!(pts_body["data"]["summary"]["priced"], 0);

    // 3. Create canvas + history contract + dedup
    let (st, created) = send_json(
        &app,
        Method::POST,
        "/api/canvas-projects",
        Some(json!({
            "title": "第1集测试",
            "project": { "nodes": [{ "id": "n1", "type": "text" }], "connections": [] }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let canvas_id = created["data"]["project"]["id"].as_str().unwrap().to_string();

    // Save identical payload -> should NOT create duplicate snapshot
    let (st, _) = send_json(
        &app,
        Method::PUT,
        &format!("/api/canvas-projects/{canvas_id}"),
        Some(json!({
            "title": "第1集测试",
            "project": { "nodes": [{ "id": "n1", "type": "text" }], "connections": [] }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, hist) = send_json(
        &app,
        Method::GET,
        &format!("/api/canvas-projects/{canvas_id}/history"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let snaps = hist["data"]["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 1, "identical save must be deduplicated");
    let ts = snaps[0]["contentUpdatedAt"].as_str().unwrap();
    assert!(DateTime::parse_from_rfc3339(ts).is_ok(), "contentUpdatedAt must be valid RFC3339: {ts}");
    let snap_id = snaps[0]["id"].as_str().unwrap();

    // GET snapshot detail returns both project and document
    let (st, snap_detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/canvas-projects/{canvas_id}/history/{snap_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(snap_detail["data"]["project"]["id"], canvas_id);
    assert!(snap_detail["data"]["project"]["nodes"].is_array());
    assert!(snap_detail["data"]["document"].is_object());

    for (path, body) in [
        (format!("/api/canvas-projects/{canvas_id}/history/{snap_id}/restore"), json!({"revision": 1})),
        ("/api/ops/canvas.document.commit".to_string(), json!({"params": {
            "canvasId": canvas_id, "expectedRevision": 0, "document": {"nodes": []}
        }})),
    ] {
        let (status, receipt) = send_json(&app, Method::POST, &path, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{receipt}");
        assert_eq!(receipt["reason"], "stale_revision");
    }
    let (_, latest) = send_json(&app, Method::GET, &format!("/api/canvas-projects/{canvas_id}"), None).await;
    assert_eq!(latest["data"]["project"]["revision"], 2);
    assert_eq!(latest["data"]["project"]["nodes"][0]["id"], "n1");

    // 4. GET /api/canvas-projects/{id}/events returns text/event-stream
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/canvas-projects/{canvas_id}/events"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let ct = sse_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.starts_with("text/event-stream"), "unexpected content-type: {ct}");
}
