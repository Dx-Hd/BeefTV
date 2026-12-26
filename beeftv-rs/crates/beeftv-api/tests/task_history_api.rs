use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, Uri},
    routing::get,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    db: Database,
    owner: String,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-history-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let storage = LocalResourceStore::from_data_dir(&dir);
        let text_replay = TextReplayHub::new();
        let plugin_registry = PluginRegistry::with_builtins();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            1,
        );
        worker.shutdown();
        let agent =
            AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.clone(), Some(worker.clone())));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: owner.clone(),
            text_replay,
            plugin_registry,
            storage,
            agent,
            worker,
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });
        Self { app, db, owner }
    }
    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(format!("/api/tasks{path}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    async fn task(&self, kind: &str, input: Value) -> String {
        let (status, row) = self
            .call(Method::POST, "", json!({"type":kind,"input":input}))
            .await;
        assert_eq!(status, StatusCode::OK, "{row}");
        row["data"]["id"].as_str().unwrap().to_owned()
    }
    async fn events(&self, id: &str, query: i64, header: i64) -> String {
        let request = Request::builder()
            .uri(format!("/api/tasks/{id}/text-events?after={query}"))
            .header("last-event-id", header)
            .body(Body::empty())
            .unwrap();
        let res = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["x-accel-buffering"], "no");
        let bytes = tokio::time::timeout(Duration::from_secs(4), to_bytes(res.into_body(), 1024 * 1024))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }
    async fn finish(self) {
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap();
    }
}

#[tokio::test]
async fn manual_text_reconnect_uses_larger_cursor_and_finishes_exactly_once() {
    let f = Fixture::new().await;
    let id = f.task("canvas_text", json!({"replay":true})).await;
    assert!(repo::claim_next_queued_task(f.db.pool()).await.unwrap().is_none());
    let path = format!("/{id}/text-deltas");
    for (n, content) in ["南", "京", "\n雨"].iter().enumerate() {
        let (status, row) = f.call(Method::POST, &path, json!({"content":content})).await;
        assert_eq!(status, StatusCode::OK, "{row}");
        assert_eq!(row["data"]["sequence"], n + 1);
    }
    let (status, page) = f.call(Method::GET, &format!("{path}?after=1"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["data"]["complete"], false);
    assert_eq!(page["data"]["deltas"].as_array().unwrap().len(), 2);
    let done = format!("/{id}/text-replay-complete");
    let (live, (status, task)) = tokio::join!(f.events(&id, 1, 2), async {
        tokio::time::sleep(Duration::from_millis(40)).await;
        f.call(Method::POST, &done, json!({"text":"南京\n雨"})).await
    });
    assert_eq!(status, StatusCode::OK, "{task}");
    assert_eq!(task["data"]["outcome"]["phase"], "ready");
    for sse in [live, f.events(&id, 2, 0).await] {
        assert_eq!(sse.matches("event: delta").count(), 1, "{sse}");
        assert!(sse.contains("id: 3") && sse.contains(r#""content":"\n雨""#));
        assert_eq!(sse.matches("event: terminal").count(), 1);
        assert!(sse.contains(r#""finalText":"南京\n雨""#));
    }
    assert_eq!(
        f.call(Method::POST, &path, json!({"content":"迟到"})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.call(Method::POST, &done, json!({"text":"覆盖"})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.call(Method::GET, &format!("{path}?after=-1"), Value::Null)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    f.finish().await;
}

#[tokio::test]
async fn worker_replay_decodes_json_and_logs_never_publish_arbitrary_payloads() {
    let f = Fixture::new().await;
    let id = f.task("canvas_text", json!({})).await;
    let pool = f.db.pool();
    assert!(repo::claim_next_queued_task(pool).await.unwrap().is_some());
    repo::append_task_text_delta(pool, &f.owner, &id, 1, r#"{"text":"字"}"#)
        .await
        .unwrap();
    repo::update_task_progress(pool, &id, "https://secret.example/?token=private_token", 20, None)
        .await
        .unwrap();
    repo::complete_task_failed(pool, &id, "Bearer private_token", "SUBMISSION_UNKNOWN")
        .await
        .unwrap();
    let sse = f.events(&id, 0, 0).await;
    assert!(sse.contains(r#""content":"字""#) && sse.contains("event: terminal"));
    let (status, logs) = f.call(Method::GET, &format!("/{id}/logs"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(logs.to_string().contains("provider_submission_unknown"));
    assert!(!logs.to_string().contains("private_token"));
    assert!(!logs.to_string().contains("secret.example"));
    assert_eq!(
        f.call(Method::GET, "/unknown-id/logs", Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    f.finish().await;
}

#[tokio::test]
async fn cancelled_task_survives_worker_restart_and_only_polls_its_original_receipt() {
    let f = Fixture::new().await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let record = requests.clone();
    let app = Router::new()
        .route(
            "/v1beta/operations/{id}",
            get(|uri: Uri| async move {
                if uri.path().ends_with("complete") {
                    Json(json!({"done":true}))
                } else if uri.path().ends_with("waiting") {
                    Json(json!({"done":false}))
                } else {
                    Json(json!({"done":true,"error":{"code":1,"message":"cancelled"}}))
                }
            })
            .post(|uri: Uri| async move {
                if uri.path().ends_with(":cancel") {
                    StatusCode::NO_CONTENT
                } else {
                    StatusCode::BAD_REQUEST
                }
            }),
        )
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                record
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", req.method(), req.uri().path()));
                async move { next.run(req).await }
            },
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut ids = Vec::new();
    for suffix in ["stop", "complete", "waiting"] {
        let id = f
            .task(
                "canvas_video",
                json!({"mode":"video","config":{
                    "model":"local","baseUrl":base,"interfaceType":"gemini-veo","apiKey":"fixture"
                }}),
            )
            .await;
        let task = repo::claim_next_queued_task(f.db.pool()).await.unwrap().unwrap();
        assert_eq!(task.id, id);
        assert!(
            repo::set_task_provider_request_id(f.db.pool(), &id, &format!("operations/{suffix}"))
                .await
                .unwrap()
        );
        let url = format!("/{id}/cancel");
        let (status, body) = f.call(Method::POST, &url, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["providerCancelStatus"], "requested");
        assert_eq!(
            f.call(Method::POST, &url, Value::Null).await.1["data"]["providerCancelAttempts"],
            0
        );
        assert_eq!(
            f.call(Method::POST, &format!("/{id}/retry"), Value::Null).await.0,
            StatusCode::CONFLICT
        );
        ids.push(id);
    }
    let registry = PluginRegistry::with_builtins();
    assert!(registry.load_from_dir("../../../plugin-packages") > 0);
    let worker = spawn_task_worker(
        f.db.clone(),
        TextReplayHub::new(),
        LocalResourceStore::from_data_dir(f.db.data_dir()),
        registry,
        1,
    );
    for (i, expected) in ["confirmed", "uncertain", "requested"].iter().enumerate() {
        let uri = format!("/{}", ids[i]);
        let mut row = Value::Null;
        for _ in 0..100 {
            row = f.call(Method::GET, &uri, Value::Null).await.1["data"].clone();
            if row["providerCancelStatus"] == *expected
                && (i < 2 || row["providerCancelError"].is_string())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(
            row["providerCancelStatus"],
            *expected,
            "{row} {:?}",
            requests.lock().unwrap()
        );
        assert_eq!(row["providerCancelAttempts"], 1);
        assert_eq!(row["status"], "cancelled");
        if i == 0 {
            assert!(row["providerCancelledAt"].is_string())
        }
        if i == 1 {
            assert_eq!(row["outcome"]["phase"], "retrievable")
        }
        if i == 2 {
            assert!(row["providerCancelError"].as_str().unwrap().contains("仍在处理"))
        }
    }
    assert_eq!(requests.lock().unwrap().len(), 6);
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|s| s.starts_with("GET ") || s.ends_with(":cancel"))
    );
    worker.shutdown();
    server.abort();
    f.finish().await;
}

#[tokio::test]
async fn unknown_submission_and_late_receipt_do_not_allow_a_second_generation() {
    let f = Fixture::new().await;
    let id = f.task("canvas_video", json!({"mode":"video"})).await;
    let pool = f.db.pool();
    repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    repo::update_task_progress(pool, &id, "submitting", 10, None)
        .await
        .unwrap();
    let url = format!("/{id}/cancel");
    let (_, first) = f.call(Method::POST, &url, Value::Null).await;
    assert_eq!(first["data"]["providerCancelStatus"], "uncertain");
    assert_eq!(first["data"]["outcome"]["regenerate"], "blocked");
    assert!(
        !repo::set_task_provider_request_id(pool, &id, "late-original")
            .await
            .unwrap()
    );
    let (a, b) = tokio::join!(
        repo::claim_provider_cancellation(pool),
        repo::claim_provider_cancellation(pool)
    );
    let leases: Vec<_> = [a.unwrap(), b.unwrap()].into_iter().flatten().collect();
    assert_eq!(leases.len(), 1);
    let lease = &leases[0];
    assert_eq!(lease.provider_request_id, "late-original");
    assert_eq!(lease.provider_cancel_attempts, 1);
    repo::record_provider_cancellation(pool, lease, repo::CancellationObservation::Unsupported)
        .await
        .unwrap();
    let (_, reply) = f.call(Method::POST, &url, Value::Null).await;
    assert_eq!(reply["data"]["providerCancelStatus"], "uncertain");
    assert_eq!(reply["data"]["outcome"]["phase"], "retrievable");
    assert!(repo::claim_next_queued_task(pool).await.unwrap().is_none());
    assert!(repo::claim_provider_cancellation(pool).await.unwrap().is_none());
    f.finish().await;
}
