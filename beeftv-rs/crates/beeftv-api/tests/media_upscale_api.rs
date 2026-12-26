//! 回环网关隔离验证个人超分的官方计价、提交、恢复和画布交付。
#[path = "media_upscale_api/gateway.rs"]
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
use beeftv_media::{ffmpeg, probe, storage::LocalResourceStore};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use support::{register, request};
use uuid::Uuid;

const ESTIMATE: &str = "/api/media-upscale/estimate";
const TASKS: &str = "/api/media-upscale/tasks";
const FLAG: &str = "BEEFTV_PERSONAL_UPSCALE_TEST";

struct Fixture {
    db: Database,
    app: Router,
    worker: TaskWorkerHandle,
    workspace: String,
    token: String,
}

fn image(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

async fn video(dir: &Path, source: bool) -> Vec<u8> {
    let path = dir.join(format!("sample-{source}.mp4"));
    let mut cmd = tokio::process::Command::new(ffmpeg::resolve_ffmpeg().unwrap());
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        if source {
            "color=s=64x48:d=1:r=8"
        } else {
            "color=s=128x96:d=1:r=8"
        },
    ]);
    if source {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo:d=1",
            "-c:a",
            "aac",
        ]);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    assert!(
        cmd.args(["-c:v", "libx264", "-threads", "1", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .await
            .unwrap()
            .success()
    );
    assert_eq!(probe::probe_video(&path).await.unwrap().has_audio, source);
    std::fs::read(path).unwrap()
}

fn authorize(dir: &Path, base: &str, token: &str) {
    let current = connection::Snapshot::load(dir).unwrap().revision;
    connection::Snapshot {
        authorization_origin: base.into(),
        provider_base_url: base.into(),
        market: "enterprise".into(),
        group: "enterprise".into(),
        account: json!({"id":33}),
        token_id: token.to_owned(),
        acked: true,
        encrypted_api_key: crypto::encrypt(dir, "personal-credential-fixture").unwrap(),
        ..connection::Snapshot::empty("connected")
    }
    .store(dir, current)
    .unwrap();
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("beeftv-upscale-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&root))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let text_replay = TextReplayHub::new();
        let storage = LocalResourceStore::from_data_dir(&root);
        let plugin_registry = PluginRegistry::with_builtins();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            1,
        );
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: workspace.clone(),
            text_replay,
            storage,
            plugin_registry,
            worker: worker.clone(),
            agent: AgentRuntime::new(WorkspaceOps::new(
                db.clone(),
                workspace.clone(),
                Some(worker.clone()),
            )),
            security: SecurityConfig {
                require_auth: true,
                ..Default::default()
            },
            rate_limiter: RateLimiter::new(),
        });
        let token = register(&app, "personalupscale").await;
        Self {
            db,
            app,
            worker,
            token,
            workspace,
        }
    }

    async fn call(&self, path: &str, body: Value, expected: u16) -> Value {
        let method = if body.is_null() {
            Method::GET
        } else {
            Method::POST
        };
        let (status, data) = request(
            &self.app,
            method,
            path,
            &self.token,
            (!body.is_null()).then_some(body),
        )
        .await;
        assert_eq!(status.as_u16(), expected, "{path} {data}");
        assert_eq!(data["code"] == 0, expected == 200, "{data}");
        assert!(!data.to_string().contains("personal-credential-fixture"));
        assert!(!data.to_string().contains("managedReceipt"));
        data["data"].clone()
    }

    async fn get(&self, path: &str) -> Value {
        self.call(path, Value::Null, 200).await
    }

    async fn done(&self, id: &str) -> Value {
        let path = format!("/api/tasks/{id}");
        for _ in 0..180 {
            let row = self.get(&path).await;
            if matches!(
                row["status"].as_str(),
                Some("failed" | "succeeded" | "cancelled")
            ) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(45)).await;
        }
        panic!("超分未完成 {}", self.get(&path).await)
    }

    async fn source(&self, user: &str, id: &str, kind: &str, bytes: &[u8]) {
        let store = LocalResourceStore::from_data_dir(self.db.data_dir());
        let mime = if kind == "image" {
            "image/png"
        } else {
            "video/mp4"
        };
        let saved = store
            .put_bytes(user, id, None, Some(mime), bytes)
            .await
            .unwrap();
        repo::create_resource(
            self.db.pool(),
            user,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: kind.into(),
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

    async fn canvas(&self, kind: &str) {
        let output = |name: &str| {
            json!({"id":name,"type":kind,"metadata":{"status":"loading",
            "taskClientOperationId":format!("confirm_{name}"),"workflowOperation":{"id":format!("{kind}.ai-upscale"),
                "config":{"resourceId":"source"}}}})
        };
        repo::create_canvas_project(
            self.db.pool(),
            &self.workspace,
            Some("personal".to_owned()),
            "画布".to_owned(),
            json!({"nodes":[output("target"),output("later"),output("cancel")],"connections":[]})
                .to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
    }

    async fn check_output(&self, done: &Value, kind: &str) {
        assert_eq!(done["status"], "succeeded", "{done}");
        let result: Value = serde_json::from_str(done["resultJson"].as_str().unwrap()).unwrap();
        let out = &result["outputs"][0];
        let id = out["resourceId"].as_str().unwrap();
        assert_ne!(id, "source");
        let r = repo::get_resource(self.db.pool(), &self.workspace, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.kind, kind);
        if kind == "video" {
            let path = LocalResourceStore::from_data_dir(self.db.data_dir())
                .resolve_path(&r.object_key)
                .unwrap();
            let info = probe::probe_video(path).await.unwrap();
            assert!(info.has_audio && info.has_video);
            assert_eq!((r.width, r.height), (128, 96));
        } else {
            assert_eq!((r.width, r.height), (8, 6));
        }
        let canvas = repo::get_canvas_project(self.db.pool(), &self.workspace, "personal")
            .await
            .unwrap()
            .unwrap();
        let doc: Value = serde_json::from_str(&canvas.payload_json).unwrap();
        let meta = &doc["nodes"][0]["metadata"];
        assert_eq!(meta["storageKey"], format!("resource:{id}"), "{doc}");
        assert_eq!(meta["taskId"], done["id"]);
        assert!(doc["nodes"][1]["metadata"]["storageKey"].is_null());
    }

    async fn close(self) {
        self.worker.shutdown();
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap();
    }
}

async fn exercise(base: &str, kind: &str) {
    assert!(base.starts_with("http://127.0.0.1:"));
    assert_eq!(connection::origin().unwrap(), base);
    let f = Fixture::new().await;
    let dir = f.db.data_dir();
    let caps = f.get("/api/media-upscale/capabilities").await;
    assert_eq!(caps["cloudProcessing"], true);
    assert_eq!(caps["maxVideoDurationMs"], 300_000);
    assert_eq!(caps["modes"].as_array().unwrap().len(), 4);
    let image_mode = kind == "image";
    let data = if image_mode {
        image(4, 3)
    } else {
        video(dir, true).await
    };
    f.source(&f.workspace, "source", kind, &data).await;
    f.source("another", "forbidden", kind, &data).await;
    f.source(&f.workspace, "broken", kind, b"invalid media")
        .await;
    f.canvas(kind).await;
    let model = if image_mode { "Standard V2" } else { "Proteus" };
    let quote = json!({"resourceId":"source","channelId":"beeftv","model":model,"mode":"precision","scale":2});
    f.call(ESTIMATE, quote.clone(), 409).await;
    authorize(dir, base, "18");
    let mut create = quote.clone();
    create["projectId"] = json!("personal");
    create["nodeId"] = json!("target");
    create["clientOperationId"] = json!("confirm_target");
    if image_mode {
        let member = support::create_team(&f.app, &f.token, "团队").await;
        assert_eq!(
            request(&f.app, Method::POST, ESTIMATE, &member, Some(quote.clone()))
                .await
                .0
                .as_u16(),
            401
        );
        for (k, v, status) in [
            ("channelId", json!("custom"), 400),
            ("scale", json!(1.5), 400),
            ("baseUrl", json!("https://example.invalid"), 400),
            ("outputFormat", json!("webp"), 400),
            ("enhancementStrength", json!("high"), 400),
            ("model", json!("Proteus"), 400),
            ("resourceId", json!("forbidden"), 404),
            ("resourceId", json!("broken"), 400),
            ("scale", json!(1), 502),
            ("scale", json!(3), 502),
            ("scale", json!(4), 502),
        ] {
            let mut invalid = quote.clone();
            invalid[k] = v;
            f.call(ESTIMATE, invalid, status).await;
        }
        for (k, v, status) in [
            ("projectId", "other", 404),
            ("nodeId", "other", 409),
            ("clientOperationId", "", 400),
            ("nodeId", "later", 409),
        ] {
            let mut invalid = create.clone();
            invalid[k] = json!(v);
            f.call(TASKS, invalid, status).await;
        }
        f.call(
            "/api/tasks",
            json!({"type":"canvas_image","operation":"media.upscale.topaz","input":{}}),
            400,
        )
        .await;
        f.call(
            "/api/tasks",
            json!({"type":"canvas_image","input":{"upscale":{"resourceId":"source"}}}),
            400,
        )
        .await;
    }
    if image_mode {
        let second = f.call(ESTIMATE, quote.clone(), 200).await;
        assert_eq!(second["reservation"], 1.75);
    }
    let q = f.call(ESTIMATE, quote, 200).await;
    assert_eq!(q["reservation"], 1.75);
    assert_eq!(q["currency"], "CNY");
    assert_eq!(q["generationSubmitted"], false);
    assert_eq!(q["source"]["width"], if image_mode { 4 } else { 64 });
    assert_eq!(q["output"]["height"], if image_mode { 6 } else { 96 });
    if !image_mode {
        assert!(q["output"]["durationMs"].as_i64().unwrap() > 0)
    }
    assert!(
        repo::list_tasks(f.db.pool(), &f.workspace, None, false, 5)
            .await
            .unwrap()
            .is_empty()
    );
    let (a, b) = tokio::join!(
        f.call(TASKS, create.clone(), 200),
        f.call(TASKS, create.clone(), 200)
    );
    let id = a["id"].as_str().unwrap();
    assert_eq!(b["id"], id);
    assert_eq!(
        a["model"],
        if image_mode {
            "topaz-standard-v2"
        } else {
            "topaz-proteus"
        }
    );
    assert_eq!(a["type"], format!("canvas_{kind}"));
    assert_eq!(a["clientContext"]["nodeId"], "target");
    let mut different = create.clone();
    different["scale"] = json!(3);
    f.call(TASKS, different, 409).await;
    let byop = f
        .get("/api/tasks/by-operation/confirm_target?projectId=personal")
        .await;
    assert_eq!(byop["id"], id);
    let recover = format!("{TASKS}/{id}/recover");
    let mut done = f.done(id).await;
    if image_mode {
        assert_eq!(done["errorCode"], "PROVIDER_POLL_PENDING", "{done}");
        authorize(dir, base, "19");
        f.call(&recover, json!({}), 409).await;
        f.call(&format!("/api/tasks/{id}/recover"), json!({}), 409)
            .await;
        authorize(dir, base, "18");
        f.call(&recover, json!({}), 200).await;
        done = f.done(id).await;
        assert_eq!(done["errorCode"], "DELIVERY_PENDING", "{done}");
        let original = repo::get_canvas_project(f.db.pool(), &f.workspace, "personal")
            .await
            .unwrap()
            .unwrap();
        let mut edited: Value = serde_json::from_str(&original.payload_json).unwrap();
        edited["nodes"][0]["metadata"]["taskClientOperationId"] = json!("a_new_confirmation");
        edited["nodes"][0]["metadata"]["content"] = json!("user-authored");
        let current = repo::update_canvas_project(
            f.db.pool(),
            &f.workspace,
            "personal",
            None,
            Some(edited.to_string()),
            Some(original.revision),
        )
        .await
        .unwrap()
        .unwrap();
        f.call(&recover, json!({}), 200).await;
        done = f.done(id).await;
        assert_eq!(done["errorCode"], "BINDING_PENDING", "{done}");
        let stored: Value = serde_json::from_str(done["resultJson"].as_str().unwrap()).unwrap();
        let unchanged = repo::get_canvas_project(f.db.pool(), &f.workspace, "personal")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.payload_json, current.payload_json);
        repo::update_canvas_project(
            f.db.pool(),
            &f.workspace,
            "personal",
            None,
            Some(original.payload_json),
            Some(current.revision),
        )
        .await
        .unwrap()
        .unwrap();
        f.call(&recover, json!({}), 200).await;
        done = f.done(id).await;
        let result: Value = serde_json::from_str(done["resultJson"].as_str().unwrap()).unwrap();
        assert_eq!(result["outputs"], stored["outputs"]);
    }
    f.check_output(&done, kind).await;
    assert_eq!(f.call(&recover, json!({}), 200).await["id"], id);
    assert_eq!(f.call(TASKS, create.clone(), 200).await["id"], id);
    let saved = repo::get_task(f.db.pool(), &f.workspace, id)
        .await
        .unwrap()
        .unwrap();
    assert!(!saved.input_json.contains("personal-credential-fixture"));
    assert!(!saved.input_json.contains(base));
    assert_eq!(saved.attempts, if image_mode { 4 } else { 1 });
    if image_mode {
        create["nodeId"] = json!("later");
        create["clientOperationId"] = json!("confirm_later");
        let second = f.call(TASKS, create, 200).await;
        let other = second["id"].as_str().unwrap();
        assert_ne!(other, id);
        let mismatched = f.done(other).await;
        assert_eq!(
            mismatched["errorCode"], "PROVIDER_POLL_PENDING",
            "{mismatched}"
        );
        f.call(&format!("{TASKS}/{other}/recover"), json!({}), 200)
            .await;
        assert_eq!(f.done(other).await["status"], "succeeded");
        let canvas = repo::get_canvas_project(f.db.pool(), &f.workspace, "personal")
            .await
            .unwrap()
            .unwrap();
        let doc: Value = serde_json::from_str(&canvas.payload_json).unwrap();
        assert_eq!(doc["nodes"][0]["metadata"]["taskId"], id);
        assert_eq!(doc["nodes"][1]["metadata"]["taskId"], other);
        assert_ne!(
            doc["nodes"][0]["metadata"]["storageKey"],
            doc["nodes"][1]["metadata"]["storageKey"]
        );
    } else {
        create["nodeId"] = json!("cancel");
        create["clientOperationId"] = json!("confirm_cancel");
        let cancel = f.call(TASKS, create, 200).await;
        let id = cancel["id"].as_str().unwrap();
        for _ in 0..100 {
            if f.get(&format!("/api/tasks/{id}")).await["providerRequestId"] == "original-2" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            f.call(&format!("/api/tasks/{id}/cancel"), json!({}), 200)
                .await["status"],
            "cancelled"
        );
        f.call(&format!("{TASKS}/{id}/recover"), json!({}), 409)
            .await;
        let mut state = Value::Null;
        for _ in 0..150 {
            state = f.get(&format!("/api/tasks/{id}")).await;
            if state["providerCancelStatus"] == "confirmed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(state["providerCancelStatus"], "confirmed", "{state}");
    }
    f.close().await;
}

#[tokio::test]
async fn official_upscale() {
    if let Ok(kind) = std::env::var(FLAG) {
        let base = std::env::var("BEEFTV_ENTERPRISE_TEST_ORIGIN").unwrap();
        exercise(&base, &kind).await;
        return;
    }
    gateway::run("image").await;
    if ffmpeg::resolve_ffmpeg().is_ok() && ffmpeg::resolve_ffprobe().is_ok() {
        gateway::run("video").await;
    } else {
        eprintln!("未找到 FFmpeg / FFprobe，跳过视频音轨实测");
    }
}
