//! 与隔离网关联调。子进程进入轮询后直接退出，下一次启动必须只取原单。
#[path = "managed_media_api/gateway.rs"]
mod gateway;
#[allow(dead_code)]
mod support;

use axum::{Router, http::Method};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_core::{connection, crypto};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use support::request;
const FLAG: &str = "BEEFTV_R05_TEST";
const KEY: &str = "managed-credential-fixture";

fn image(width: u32) -> Vec<u8> {
    let mut data = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, 3)
        .write_to(&mut data, image::ImageFormat::Png)
        .unwrap();
    data.into_inner()
}

fn authorize(dir: &Path, base: &str) {
    let current = connection::Snapshot::load(dir).unwrap().revision;
    let mut snapshot = connection::Snapshot {
        authorization_origin: base.into(),
        provider_base_url: base.into(),
        market: "enterprise".into(),
        group: "enterprise".into(),
        account: json!({"id":33}),
        token_id: "19".into(),
        acked: true,
        encrypted_api_key: crypto::encrypt(dir, KEY).unwrap(),
        ..connection::Snapshot::empty("connected")
    };
    let (conn, target) = snapshot.credential(dir).unwrap().fingerprints();
    snapshot.catalog = Some(
        json!({"connectionFingerprint":conn,"targetFingerprint":target,
     "models":[
       {"id":"still","capability":"image","protocol":"openai-image"},
       {"id":"motion","capability":"video","protocol":"openai-videos"},
       {"id":"voice","capability":"audio","protocol":"openai-audio"}]}),
    );
    snapshot.store(dir, current).unwrap();
}

fn state(db: &Database, user: &str) -> AppState {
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
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), user.into(), None));
    AppState {
        db: db.clone(),
        workspace_id: user.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    }
}

struct Fixture {
    db: Database,
    app: Router,
    workspace: String,
}
impl Fixture {
    async fn open(mode: &str) -> Self {
        let base = std::env::var("BEEFTV_ENTERPRISE_TEST_ORIGIN").unwrap();
        assert!(base.starts_with("http://127.0.0.1:"));
        let temp = std::env::temp_dir();
        assert!(
            temp.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("official-media-")
        );
        let root = temp.join("workspace");
        let db = Database::open(&DbConfig::from_data_dir(&root))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        if mode == "start" {
            authorize(db.data_dir(), &base);
        }
        let app = build_router(state(&db, &workspace));
        Self { db, app, workspace }
    }
    async fn source(&self, user: &str, id: &str, bytes: &[u8]) {
        let store = LocalResourceStore::from_data_dir(self.db.data_dir());
        let mime = "image/png";
        let saved = store
            .put_bytes(user, id, None, Some(mime), bytes)
            .await
            .unwrap();
        repo::create_resource(
            self.db.pool(),
            user,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: "image".into(),
                provider: "local".to_owned(),
                object_key: saved.object_key,
                public_url: String::new(),
                size: saved.size,
                mime_type: saved.mime_type,
                etag: saved.etag,
                width: 0,
                height: 0,
                duration_ms: 0,
            },
        )
        .await
        .unwrap();
    }

    async fn call(&self, path: &str, body: Option<Value>, status: u16) -> Value {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let (code, v) = request(&self.app, method, path, "", body).await;
        assert_eq!(code.as_u16(), status, "{path} {v}");
        assert_eq!(v["code"] == 0, status == 200, "{path} {v}");
        for needle in [KEY, "managedReceipt", "fixture-private-link"] {
            assert!(!v.to_string().contains(needle), "敏感信息出现在客户端");
        }
        v["data"].clone()
    }
    async fn submit(&self, body: Value) -> String {
        self.call("/api/tasks", Some(body), 200).await["id"]
            .as_str()
            .unwrap()
            .into()
    }
    async fn wait(&self, id: &str, stage: &str) -> Value {
        let path = format!("/api/tasks/{id}");
        for _ in 0..300 {
            let row = self.call(&path, None, 200).await;
            if row["stage"] == stage
                || matches!(
                    row["status"].as_str(),
                    Some("failed" | "succeeded" | "cancelled")
                )
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        panic!("任务超时 {}", self.call(&path, None, 200).await);
    }
    async fn success(&self, id: &str) -> Value {
        let row = self.wait(id, "terminal").await;
        assert_eq!(row["status"], "succeeded", "{row}");
        serde_json::from_str(row["resultJson"].as_str().unwrap()).unwrap()
    }
    async fn recover(&self, id: &str) -> Value {
        let row = self
            .call(&format!("/api/tasks/{id}/recover"), Some(json!({})), 200)
            .await;
        assert_eq!(row["id"], id);
        self.success(id).await
    }
}

fn media(kind: &str, op: &str) -> Value {
    let (model, protocol) = match kind {
        "video" => ("motion", "openai-videos"),
        "audio" => ("voice", "openai-audio"),
        _ => ("still", "openai-image"),
    };
    json!({"type":format!("canvas_{kind}"),"operation":kind,"model":format!("beeftv::{model}"),
     "prompt":op,"input":{"mode":kind,"prompt":op,"metadata":{"clientOperationId":op},
       "config":{"model":model,"credentialRef":"beeftv","apiKey":"","secretKey":"","headers":[],
      "channelId":"beeftv","interfaceType":protocol}}})
}
fn reference(id: &str) -> Value {
    json!({"id":id,"storageKey":format!("resource:{id}"),"dataUrl":"","type":"image/png"})
}
fn edit() -> Value {
    let mut body = media("image", "picture-edit");
    let input = &mut body["input"];
    input["referenceImages"] = json!([reference("sample-a")]);
    input["mask"] = reference("sample-b");
    input["config"]["count"] = json!("2");
    input["config"]["quality"] = json!("high");
    input["config"]["systemPrompt"] = json!("system");
    input["config"]["size"] = json!("16:9");
    body
}

async fn start(f: &Fixture) {
    f.source(&f.workspace, "sample-a", &image(5)).await;
    f.source(&f.workspace, "sample-b", &image(6)).await;
    let mut bad = media("video", "mode-conflict");
    bad["type"] = json!("canvas_image");
    f.call("/api/tasks", Some(bad), 400).await;
    let id = f.submit(edit()).await;
    assert_eq!(id, f.submit(edit()).await);
    let mut conflict = edit();
    conflict["prompt"] = json!("other");
    f.call("/api/tasks", Some(conflict), 409).await;
    let row = f.wait(&id, "polling").await;
    assert_eq!(row["stage"], "polling", "{row}");
    assert_eq!(row["providerRequestId"], id);
}

async fn collect(f: &Fixture) {
    let original = f.submit(edit()).await;
    let id = original.as_str();
    let fail = f.wait(id, "terminal").await;
    assert_eq!(fail["errorCode"], "DELIVERY_PENDING", "{fail}");
    let saved: Value = serde_json::from_str(fail["resultJson"].as_str().unwrap()).unwrap();
    let out = f.recover(id).await;
    assert_eq!(out["outputs"].as_array().unwrap().len(), 2, "{out}");
    assert!(out["outputs"][0]["resourceId"].is_string(), "{out}");
    assert_eq!(out["outputs"][0], saved["outputs"][0]);
    assert_eq!(out["chargedQuota"], 7);
    assert_eq!(out["usage"]["total_tokens"], 42);
    assert_eq!(out["imageLayers"][0]["name"], "foreground");
    assert_eq!(out["billingState"], "settled");
    let states:(String,String,String,String)=sqlx::query_as(
     "SELECT beef_billing_state,beef_usage_state,image_job_id,beef_reconcile_deadline FROM tasks WHERE id=?")
      .bind(id).fetch_one(f.db.pool()).await.unwrap();
    assert_eq!(states.0, "settled");
    assert_eq!(states.1, "completed");
    assert_eq!(states.2, "image-job");
    assert!(!states.3.is_empty());
    assert_eq!(id, f.submit(edit()).await);
    let mut video = media("video", "queued-video");
    video["input"]["referenceImages"] = json!([reference("sample-a"), reference("sample-b")]);
    video["input"]["metadata"] = json!({"clientOperationId":"queued-video","videoStartFrameNodeId":"sample-b","videoEndFrameNodeId":"sample-b",
     "videoReferenceOrder":["sample-b","sample-a"]});
    video["input"]["config"]["videoSeconds"] = json!("6");
    video["input"]["config"]["vquality"] = json!("2160");
    let id = f.submit(video).await;
    f.success(&id).await;
    let mut audio = media("audio", "read-aloud");
    audio["input"]["config"]["audioVoice"] = json!("speaker");
    audio["input"]["config"]["audioSpeed"] = json!("1.25");
    let id = f.submit(audio).await;
    let fail = f.wait(&id, "terminal").await;
    assert_eq!(fail["errorCode"], "PROVIDER_POLL_PENDING", "{fail}");
    f.call(&format!("/api/tasks/{id}/retry"), Some(json!({})), 409)
        .await;
    let query = f
        .call(
            &format!("/api/tasks/{id}/query-provider"),
            Some(json!({})),
            200,
        )
        .await;
    assert_eq!(query["recovered"], false);
    assert_eq!(query["task"]["errorCode"], "PROVIDER_POLL_PENDING");
    let out = f.recover(&id).await;
    assert_eq!(out["billingState"], "settled");
}
async fn legacy(f: &Fixture) {
    let mut video = media("video", "legacy-motion");
    video["input"]["config"]["videoSeconds"] = json!("8");
    let id = f.submit(video).await;
    f.success(&id).await;
    let mut speech = media("audio", "legacy-speech");
    speech["input"]["config"]["audioVoice"] = json!("speaker");
    let id = f.submit(speech).await;
    f.success(&id).await;
    let mut stream = media("audio", "legacy-stream");
    stream["input"]["metadata"]["audioOperation"] = json!("generate");
    let id = f.submit(stream).await;
    f.success(&id).await;
    let id = f.submit(media("audio", "legacy-error")).await;
    let fail = f.wait(&id, "terminal").await;
    assert_eq!(fail["errorCode"], "SUBMISSION_UNKNOWN", "{fail}");
    f.call(&format!("/api/tasks/{id}/retry"), Some(json!({})), 409)
        .await;
}

#[tokio::test]
async fn official_media() {
    let Ok(mode) = std::env::var(FLAG) else {
        return gateway::run().await;
    };
    if mode == "content-headers" {
        let f = Fixture::open("start").await;
        return gateway::cancel_legacy_video(&f).await;
    }
    let f = Fixture::open(&mode).await;
    match mode.as_str() {
        "start" => start(&f).await,
        "collect" => collect(&f).await,
        "legacy" => legacy(&f).await,
        "rejected" => {
            for (kind, op) in [
                ("video", "no-protocol"),
                ("audio", "invalid-protocol"),
                ("audio", "request-failure"),
            ] {
                let id = f.submit(media(kind, op)).await;
                let row = f.wait(&id, "terminal").await;
                assert_eq!(row["errorCode"], "REQUEST_NOT_SENT", "{row}");
                assert_eq!(row["providerRequestId"].as_str().unwrap_or(""), "");
            }
        }
        _ => unreachable!(),
    }
}
