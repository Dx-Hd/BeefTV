//! 网页同形的个人任务请求。两个独立回环地址模拟渠道和产物 CDN。
#[allow(dead_code)]
mod support;
use axum::{
    Router,
    http::{Method, StatusCode},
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
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use support::request;
use uuid::Uuid;

#[path = "plugin_delivery_api/upstream.rs"]
mod upstream;
#[path = "plugin_delivery_api/correlation.rs"]
mod correlation;
use upstream::Server;

struct Workspace {
    db: Database,
    owner: String,
    app: Router,
    worker: TaskWorkerHandle,
    server: Server,
}

impl Workspace {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("plugin-delivery-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let server = Server::start().await;
        let (app, worker) = Self::router(&db, &owner);
        Self {
            db,
            owner,
            app,
            worker,
            server,
        }
    }
    fn router(db: &Database, user: &str) -> (Router, TaskWorkerHandle) {
        let plugin_registry = PluginRegistry::with_builtins();
        assert!(plugin_registry.load_from_dir("../../../plugin-packages") > 0);
        let storage = LocalResourceStore::from_data_dir(db.data_dir());
        let text_replay = TextReplayHub::new();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            1,
        );
        let agent = AgentRuntime::new(WorkspaceOps::new(
            db.clone(),
            user.to_owned(),
            Some(worker.clone()),
        ));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: user.to_owned(),
            storage,
            worker: worker.clone(),
            plugin_registry,
            text_replay,
            agent,
            security: SecurityConfig {
                require_auth: false,
                ..Default::default()
            },
            rate_limiter: RateLimiter::new(),
        });
        (app, worker)
    }
    fn request(&self, kind: &str, protocol: &str, model: &str, params: Value) -> Value {
        let mut config = json!({"model":model,"baseUrl":format!("{}/v1",self.server.origin),
            "apiKey":"synthetic-delivery-key","headers":[{"name":"x-channel-proof","value":"test-private-marker"}],
            "interfaceType":protocol});
        config
            .as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        json!({"type":format!("canvas_{kind}"),"model":model,"prompt":"test","operation":kind,
            "input":{"mode":kind,"config":config},"clientOperationId":Uuid::new_v4().to_string()})
    }
    async fn submit(&self, job: Value) -> Value {
        let (code, doc) = request(&self.app, Method::POST, "/api/tasks", "", Some(job)).await;
        assert_eq!(code, StatusCode::OK, "{doc}");
        self.wait(doc["data"]["id"].as_str().unwrap()).await
    }
    async fn image(&self, name: &str) -> Value {
        self.submit(self.request("image", "openai-image", name, json!({})))
            .await
    }
    async fn recover(&self, task: &Value) -> Value {
        let id = task["id"].as_str().unwrap();
        let (code, doc) = request(
            &self.app,
            Method::POST,
            &format!("/api/tasks/{id}/recover"),
            "",
            None,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{doc}");
        self.wait(id).await
    }
    async fn wait(&self, id: &str) -> Value {
        for _ in 0..300 {
            let (status, doc) = request(
                &self.app,
                Method::GET,
                &format!("/api/tasks/{id}"),
                "",
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let task = &doc["data"];
            for forbidden in [
                "synthetic-delivery-key",
                "test-private-marker",
                "private-result-param",
                "private-error-data",
            ] {
                assert!(!task.to_string().contains(forbidden));
            }
            if matches!(
                task["status"].as_str(),
                Some("succeeded" | "failed" | "cancelled")
            ) {
                return task.clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        panic!("task did not finish");
    }
    async fn verify(&self, task: &Value) {
        assert_eq!(task["status"], "succeeded", "{task}");
        let result: Value = serde_json::from_str(task["resultJson"].as_str().unwrap()).unwrap();
        let output = &result["outputs"][0];
        let row = repo::get_resource(
            self.db.pool(),
            &self.owner,
            output["resourceId"].as_str().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(row.mime_type, "image/png");
        assert_eq!((row.width, row.height), (11, 13));
        assert_eq!(
            LocalResourceStore::from_data_dir(self.db.data_dir())
                .read_bytes(&row.object_key)
                .await
                .unwrap(),
            self.server.png.as_ref().as_slice()
        );
    }
    async fn finish(self) {
        self.worker.shutdown();
        let root = self.db.data_dir().to_owned();
        self.db.pool().close().await;
        drop(self);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn installed_protocols_receive_actual_canvas_options() {
    let s = Workspace::start().await;
    for (voice, format, speed, instructions) in [
        ("echo", "wav", 1.25, "轻声，带停顿"),
        ("verse", "opus", 0.85, "按字朗读"),
    ] {
        let task=s.submit(s.request("audio","openai-audio","fixture-tts",json!({
            "audioVoice":voice,"audioFormat":format,"audioSpeed":speed.to_string(),"audioInstructions":instructions
        }))).await;
        assert_eq!(task["status"], "succeeded", "{task}");
        let body = s.server.latest();
        assert_eq!(body["voice"], voice);
        assert_eq!(body["response_format"], format);
        assert_eq!(body["speed"], speed);
        assert_eq!(body["instructions"], instructions);
    }
    for protocol in ["openai-images", "openai-image"] {
        let task = s
            .submit(s.request(
                "image",
                protocol,
                "background",
                json!({"transparentBackground":"true"}),
            ))
            .await;
        s.verify(&task).await;
        assert_eq!(s.server.latest()["background"], "transparent");
    }
    let task=s.submit(s.request("image","volcengine-ark-image","seedream-5-0",json!({
        "seedreamMode":"group","seedreamMaxImages":"3","size":"2K","seedreamWatermark":"true",
        "seedreamOutputFormat":"jpeg","seedreamOptimize":"standard"
    }))).await;
    s.verify(&task).await;
    let body = s.server.latest();
    assert_eq!(body["watermark"], true, "{body}");
    assert_eq!(body["output_format"], "jpeg");
    assert_eq!(body["sequential_image_generation"], "auto");
    assert_eq!(body["sequential_image_generation_options"]["max_images"], 3);
    assert_eq!(body["optimize_prompt_options"]["mode"], "standard");
    s.finish().await;
}

#[tokio::test]
async fn same_origin_auth_is_retained_and_cdn_redirect_is_anonymous() {
    let s = Workspace::start().await;
    for case in ["protected", "redirect", "other"] {
        s.verify(&s.image(case).await).await;
    }
    assert_eq!(s.server.count(), 3);
    let hits = s.server.gets();
    assert_eq!(hits.len(), 4);
    assert!(hits[0].authorized && hits[0].custom);
    assert!(hits[1].authorized && hits[1].custom);
    for hit in &hits[2..] {
        assert!(hit.cdn && !hit.authorized && !hit.custom);
    }
    s.finish().await;
}

#[tokio::test]
async fn broken_transfer_resumes_only_against_matching_validator_after_worker_restart() {
    let mut s = Workspace::start().await;
    let failed = s.image("resume").await;
    assert_eq!(failed["errorCode"], "DELIVERY_PENDING", "{failed}");
    let hits = s.server.gets();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[1].range, "bytes=32-");
    assert_eq!(hits[1].validator, "\"image-v1\"");
    let folder = s.db.data_dir().join("pending-media");
    for item in std::fs::read_dir(&folder).unwrap() {
        let bytes = std::fs::read(item.unwrap().path()).unwrap();
        assert!(bytes.starts_with(b"enc:"));
        assert!(!String::from_utf8_lossy(&bytes).contains("private-result-param"));
    }
    s.worker.shutdown();
    (s.app, s.worker) = Workspace::router(&s.db, &s.owner);
    s.server.release();
    let ready = s.recover(&failed).await;
    s.verify(&ready).await;
    let hits = s.server.gets();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[2].range, "bytes=32-");
    assert_eq!(hits[2].validator, "\"image-v1\"");
    assert!(hits.iter().all(|v| v.authorized && v.custom));
    assert_eq!(s.server.count(), 1);
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
    s.finish().await;
}

#[tokio::test]
async fn stale_byte_range_is_discarded_and_error_page_never_becomes_a_resource() {
    let s = Workspace::start().await;
    let task = s.image("html").await;
    assert_eq!(task["status"], "failed", "{task}");
    assert_eq!(task["errorCode"], "DELIVERY_PENDING");
    assert_eq!(task["outcome"]["phase"], "retrievable");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM resources")
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    assert_eq!(n, 0);
    s.server.release();
    s.verify(&s.recover(&task).await).await;
    assert_eq!(s.server.count(), 1);
    s.verify(&s.image("changed").await).await;
    let hits = s.server.gets();
    assert_eq!(hits.len(), 5);
    assert_eq!(hits[3].range, "bytes=32-");
    assert!(hits[4].range.is_empty());
    assert_eq!(s.server.count(), 2);
    s.finish().await;
}

#[tokio::test]
async fn known_rejection_local_error_and_unconfirmed_send_are_distinct() {
    let s = Workspace::start().await;
    let mut unsupported = s.request("image", "volcengine-ark-image", "fixture", json!({}));
    let source = json!({"dataUrl":"data:image/png;base64,YQ=="});
    unsupported["input"]["referenceImages"] = json!([source]);
    unsupported["input"]["mask"] = source;
    let local = s.submit(unsupported).await;
    assert_eq!(local["errorCode"], "REQUEST_NOT_SENT", "{local}");
    assert_eq!(local["outcome"]["regenerate"], "allowed");
    assert_eq!(s.server.count(), 0);
    let rejected = s.image("moderation").await;
    assert_eq!(rejected["outcome"]["phase"], "failed", "{rejected}");
    assert_eq!(rejected["outcome"]["reason"], "input_rejected");
    assert_eq!(rejected["outcome"]["regenerate"], "confirm");
    let denied = s.image("denied").await;
    assert_eq!(denied["outcome"]["phase"], "failed");
    assert_eq!(denied["outcome"]["regenerate"], "confirm");
    for model in ["disconnected", "gateway", "redirect-post"] {
        let pending = s.image(model).await;
        assert_eq!(
            pending["errorCode"], "SUBMISSION_UNKNOWN",
            "{model}: {pending}"
        );
        assert_eq!(pending["outcome"]["regenerate"], "blocked");
        let id = pending["id"].as_str().unwrap();
        for verb in ["recover", "retry"] {
            let (code, _) = request(
                &s.app,
                Method::POST,
                &format!("/api/tasks/{id}/{verb}"),
                "",
                None,
            )
            .await;
            assert_eq!(code, StatusCode::CONFLICT);
        }
    }
    assert_eq!(s.server.count(), 5);
    s.finish().await;
}
