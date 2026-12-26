use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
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
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    app: Router,
    db: Database,
    owner: String,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-receipts-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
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
        // 单独观察受理和重新入队，不连接模型，也不与消费者竞速。
        worker.shutdown();
        let agent =
            AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.clone(), Some(worker.clone())));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: owner.clone(),
            text_replay,
            storage,
            plugin_registry,
            worker,
            agent,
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
        let response = self.app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn failed_task(&self, code: &str, upstream: &str, result: Option<Value>) -> String {
        let pool = self.db.pool();
        let (status, body) = self
            .call(
                Method::POST,
                "",
                json!({
                    "type":"canvas_video","projectId":"canvas-one","input":{"mode":"video"}
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let task = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
        assert_eq!(task.id, body["data"]["id"]);
        if !upstream.is_empty() {
            assert!(
                repo::set_task_provider_request_id(pool, &task.id, upstream)
                    .await
                    .unwrap()
            );
        }
        if let Some(value) = result {
            assert!(
                repo::checkpoint_task_delivery(pool, &task.id, &value.to_string(), code)
                    .await
                    .unwrap()
            );
        }
        assert!(
            repo::complete_task_failed(pool, &task.id, "失败", code)
                .await
                .unwrap()
        );
        task.id
    }

    async fn finish(self) {
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap();
    }
}

#[tokio::test]
async fn same_receipt_is_atomic_with_bindings_and_rejects_changed_content() {
    let f = Fixture::new().await;
    let key = "generation:20261226-first";
    let canvas = repo::create_canvas_project(
        f.db.pool(),
        &f.owner,
        None,
        "镜头".into(),
        json!({"nodes":[{"id":"node-1"}]}).to_string(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    let mut nested = json!({
        "projectId":canvas.id,"type":"canvas_video","prompt":"海边",
        "canvasProjectId":canvas.id,"nodeId":"node-1",
        "input":{"config":{"apiKey":"fixture-key","headers":[{"name":"Authorization","value":"fixture-header"}]},
        "metadata":{"clientOperationId":key, "nodeId":"node-1"}}
    });
    let mut top = nested.clone();
    top["input"]["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("clientOperationId");
    top["clientOperationId"] = json!(key);
    let (a, b) = tokio::join!(
        f.call(Method::POST, "", nested.clone()),
        f.call(Method::POST, "", top.clone())
    );
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_eq!(b.0, StatusCode::OK, "{}", b.1);
    assert_eq!(a.1["data"]["id"], b.1["data"]["id"]);
    assert_eq!(a.1["data"]["outcome"]["phase"], "running");
    assert_eq!(a.1["data"]["clientOperationId"], key);
    assert_eq!(a.1["data"]["clientContext"]["nodeId"], "node-1");
    assert!(!a.1.to_string().contains("fixture-"));
    assert!(!a.1.to_string().contains("Encrypted"));
    let id = a.1["data"]["id"].as_str().unwrap();
    let list = repo::list_tasks(f.db.pool(), &f.owner, None, false, 50)
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].input_json.contains("headersEncrypted"));
    assert!(list[0].input_json.contains("apiKeyEncrypted"));
    assert!(!list[0].input_json.contains("fixture-"));
    assert_eq!(
        repo::list_task_bindings_by_task(f.db.pool(), &f.owner, id)
            .await
            .unwrap()
            .len(),
        1
    );
    let url = format!("/by-operation/{key}?projectId={}", canvas.id);
    let (status, found) = f.call(Method::GET, &url, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found["data"]["id"], id);
    assert_eq!(
        f.call(
            Method::GET,
            &format!("/by-operation/{key}?projectId=other"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert!(
        repo::task_by_operation(f.db.pool(), "other", key)
            .await
            .unwrap()
            .is_none()
    );
    nested["prompt"] = json!("山谷");
    assert_eq!(f.call(Method::POST, "", nested).await.0, StatusCode::CONFLICT);
    top["input"]["metadata"]["clientOperationId"] = json!("another-receipt");
    assert_eq!(f.call(Method::POST, "", top).await.0, StatusCode::BAD_REQUEST);
    f.finish().await;
}

#[tokio::test]
async fn pending_provider_query_only_requeues_original_receipt_once() {
    let f = Fixture::new().await;
    let id = f.failed_task("PROVIDER_POLL_PENDING", "existing-job", None).await;
    let row = f.call(Method::GET, &format!("/{id}"), Value::Null).await.1;
    assert_eq!(
        row["data"]["outcome"],
        json!({"phase":"retrievable","regenerate":"blocked","reason":"provider_result_pending"})
    );
    assert_eq!(
        f.call(Method::POST, &format!("/{id}/retry"), Value::Null).await.0,
        StatusCode::CONFLICT
    );
    let query = format!("/{id}/query-provider");
    let consume = async {
        for _ in 0..100 {
            if let Some(task) = repo::claim_next_queued_task(f.db.pool()).await.unwrap() {
                assert_eq!(task.id, id);
                assert_eq!(task.provider_request_id, "existing-job");
                assert_eq!(task.error_code, "PROVIDER_POLL_PENDING");
                assert!(
                    repo::complete_task_succeeded(
                        f.db.pool(),
                        &id,
                        &json!({"outputs":[{"resourceId":"from-original"}]}).to_string(),
                        ""
                    )
                    .await
                    .unwrap()
                );
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("没有收到原单查询任务");
    };
    let (first, second, ()) = tokio::join!(
        f.call(Method::POST, &query, Value::Null),
        f.call(Method::POST, &query, Value::Null),
        consume
    );
    let (pass, conflict) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(pass.0, StatusCode::OK, "{}", pass.1);
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    assert_eq!(pass.1["data"]["recovered"], true);
    assert_eq!(pass.1["data"]["providerStatus"], "succeeded");
    assert_eq!(pass.1["data"]["task"]["id"], id);
    assert_eq!(pass.1["data"]["task"]["outcome"]["phase"], "ready");
    assert!(repo::claim_next_queued_task(f.db.pool()).await.unwrap().is_none());
    f.finish().await;
}

#[tokio::test]
async fn delivery_recovery_preserves_partial_outputs_and_does_not_regenerate() {
    let f = Fixture::new().await;
    let evidence = json!({"mode":"video","outputs":[{"resourceId":"clip-A"}],"deliverySlots":[0],"expectedOutputs":2});
    let id = f
        .failed_task("DELIVERY_PENDING", "", Some(evidence.clone()))
        .await;
    let (status, resumed) = f.call(Method::POST, &format!("/{id}/recover"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["data"]["outcome"]["phase"], "fetching");
    let row = repo::claim_next_queued_task(f.db.pool()).await.unwrap().unwrap();
    assert_eq!(row.error_code, "DELIVERY_PENDING");
    assert_eq!(serde_json::from_str::<Value>(&row.result_json).unwrap(), evidence);
    let full = json!({"outputs":[{"resourceId":"clip-A"},{"resourceId":"clip-B"}]}).to_string();
    assert!(
        repo::complete_task_succeeded(f.db.pool(), &id, &full, "")
            .await
            .unwrap()
    );
    let ready = f.call(Method::GET, &format!("/{id}"), Value::Null).await.1;
    assert_eq!(ready["data"]["outcome"]["phase"], "ready");
    assert_eq!(
        f.call(Method::POST, &format!("/{id}/retry"), Value::Null).await.0,
        StatusCode::CONFLICT
    );
    f.finish().await;
}

#[tokio::test]
async fn reject_uncertain_resubmission_and_allow_only_proven_local_retry() {
    let f = Fixture::new().await;
    let id = f.failed_task("SUBMISSION_UNKNOWN", "", None).await;
    for action in ["retry", "recover", "query-provider"] {
        assert_eq!(
            f.call(Method::POST, &format!("/{id}/{action}"), Value::Null)
                .await
                .0,
            StatusCode::CONFLICT
        );
    }
    let blocked =
        json!({"type":"canvas_video","projectId":"canvas-one","input":{"metadata":{"retryOf":id}}});
    assert_eq!(f.call(Method::POST, "", blocked).await.0, StatusCode::CONFLICT);
    let terminal = f.failed_task("UPSTREAM_FAILED", "closed-job", None).await;
    let failure = f.call(Method::GET, &format!("/{terminal}"), Value::Null).await.1;
    assert_eq!(failure["data"]["outcome"]["regenerate"], "confirm");
    assert_eq!(
        f.call(Method::POST, &format!("/{terminal}/retry"), Value::Null)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let safe = f.failed_task("PROVIDER_NOT_CONFIGURED", "", None).await;
    let (status, retried) = f.call(Method::POST, &format!("/{safe}/retry"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried["data"]["id"], safe);
    assert_eq!(retried["data"]["status"], "queued");
    let claimed = repo::claim_next_queued_task(f.db.pool()).await.unwrap().unwrap();
    assert_eq!(claimed.id, safe);
    assert_eq!(claimed.error_code, "RETRY_AUTHORIZED");
    assert_eq!(claimed.attempts, 2);
    f.finish().await;
}

#[tokio::test]
async fn confirmation_is_bound_to_live_input_and_result() {
    let f = Fixture::new().await;
    let id = f.failed_task("UPSTREAM_FAILED", "terminal-job", None).await;
    let snapshot = f.call(Method::GET, &format!("/{id}"), Value::Null).await.1;
    let mut new = json!({
        "type":"canvas_video","projectId":"canvas-one","input":{"metadata":{
            "clientOperationId":"confirmed-new-001","retryOf":id,
            "retryOutcome":snapshot["data"]["outcome"],"retryInputHash":"stale"
        }}
    });
    assert_eq!(
        f.call(Method::POST, "", new.clone()).await.0,
        StatusCode::CONFLICT
    );
    new["input"]["metadata"]["retryInputHash"] = snapshot["data"]["retryInputHash"].clone();
    let (status, created) = f.call(Method::POST, "", new.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_ne!(created["data"]["id"], id);
    assert_eq!(created["data"]["retryOf"], id);
    assert_eq!(
        f.call(Method::POST, "", new).await.1["data"]["id"],
        created["data"]["id"]
    );
    assert_eq!(
        repo::list_tasks(f.db.pool(), &f.owner, None, false, 20)
            .await
            .unwrap()
            .len(),
        2
    );
    f.finish().await;
}
