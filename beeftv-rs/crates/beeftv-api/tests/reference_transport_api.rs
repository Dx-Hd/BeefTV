//! 通过网页同形 /tasks 请求和真正的 multipart/JSON 协议请求验证参考媒体。
#[allow(dead_code)]
mod support;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Multipart, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    routing::{post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{
    Database, DbConfig,
    repo::{self, CreateResourceInput},
};
use beeftv_media::{
    r2::{self, ReferenceStorageConfig},
    storage::LocalResourceStore,
};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::{
    plugin_runtime::{PluginRegistry, ProtocolEngine, ProtocolPlugin, ProtocolPluginManifest},
    plugin_v2::parse_v2_manifest_providers,
};
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, references, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Cursor,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::request;
use tokio::net::TcpListener;
use uuid::Uuid;

fn png(color: u8) -> Vec<u8> {
    let frame = image::GrayImage::from_pixel(2, 2, image::Luma([color]));
    let mut buf = Cursor::new(vec![]);
    frame.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

#[derive(Default)]
struct Record {
    edits: Vec<HashMap<String, Vec<u8>>>,
    requests: Vec<Value>,
    objects: HashMap<String, Bytes>,
    puts: usize,
    reads: usize,
}
type Log = Arc<Mutex<Record>>;

fn output() -> Json<Value> {
    Json(json!({"data":[{"b64_json":STANDARD.encode(png(7))}]}))
}

async fn edits(State(log): State<Log>, mut form: Multipart) -> Json<Value> {
    let mut files = HashMap::new();
    while let Some(field) = form.next_field().await.unwrap() {
        if field.file_name().is_some() {
            let name = field.name().unwrap().to_owned();
            assert!(
                files
                    .insert(name, field.bytes().await.unwrap().to_vec())
                    .is_none()
            );
        }
    }
    log.lock().unwrap().edits.push(files);
    output()
}
async fn inspection(State(log): State<Log>, Json(req): Json<Value>) -> Json<Value> {
    log.lock().unwrap().requests.push(req);
    output()
}
async fn save(State(log): State<Log>, uri: Uri, headers: HeaderMap, data: Bytes) -> StatusCode {
    assert!(uri.path().starts_with("/fixtures/beeftv/references/"));
    assert!(
        headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("AWS4-HMAC-SHA256 ")
    );
    let mut r = log.lock().unwrap();
    r.objects.insert(uri.path().into(), data);
    r.puts += 1;
    StatusCode::OK
}
async fn get(State(log): State<Log>, uri: Uri, headers: HeaderMap) -> Bytes {
    assert!(uri.query().unwrap().contains("X-Amz-Signature"));
    assert!(!headers.contains_key("authorization"));
    let mut r = log.lock().unwrap();
    r.reads += 1;
    r.objects[uri.path()].clone()
}

async fn head(State(log): State<Log>, uri: Uri, headers: HeaderMap) -> axum::response::Response {
    assert!(
        headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("AWS4-HMAC-SHA256 ")
    );
    let r = log.lock().unwrap();
    let mut builder = axum::response::Response::builder();
    if let Some(object) = r.objects.get(uri.path()) {
        builder = builder.header("content-length", object.len()).header(
            "x-amz-meta-beeftv-sha256",
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(object)),
        );
    } else {
        builder = builder.status(StatusCode::NOT_FOUND);
    }
    builder.body(axum::body::Body::empty()).unwrap()
}

const PROTOCOL: &str = "fixture-transport";
fn install(registry: &PluginRegistry, doc: Value) {
    let (name, version, spec) = parse_v2_manifest_providers(&doc.to_string())
        .unwrap()
        .remove(0);
    registry.register(ProtocolPlugin {
        manifest: ProtocolPluginManifest {
            id: spec.id.clone(),
            name,
            version,
            kind: spec.primary_kind(),
            entry: "declarative-v2".into(),
            builtin: false,
        },
        engine: ProtocolEngine::DeclarativeV2(Box::new(spec)),
        raw_manifest: Some(doc),
    });
}

struct Site {
    app: Router,
    db: Database,
    user: String,
    store: LocalResourceStore,
    worker: TaskWorkerHandle,
    registry: PluginRegistry,
    origin: String,
    log: Log,
    server: tokio::task::JoinHandle<()>,
}

impl Site {
    async fn start() -> Self {
        let addr = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", addr.local_addr().unwrap());
        let log = Log::default();
        let api = Router::new()
            .route("/v1/images/edits", post(edits))
            .route("/v1/check", post(inspection))
            .route("/fixtures/beeftv/{*key}", put(save).get(get).head(head))
            .with_state(log.clone());
        let server = tokio::spawn(async move {
            axum::serve(addr, api).await.unwrap();
        });
        let dir = std::env::temp_dir().join(format!("beeftv-ref-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let user = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let store = LocalResourceStore::from_data_dir(&dir);
        let text_replay = TextReplayHub::new();
        let registry = PluginRegistry::with_builtins();
        install(
            &registry,
            serde_json::from_str(include_str!(
                "../../../../plugin-packages/openai-images/manifest.json"
            ))
            .unwrap(),
        );
        install(
            &registry,
            json!({"apiVersion":"beeftv.plugin/v2","name":"Fixture","contributes":{"providers":[{
                "id":PROTOCOL,"capabilities":["image"],"requiresPublicMediaUrls":true,
                "mediaTransport":{"image":"inline","video":"url","audio":"url"},
                "create":{"method":"POST","path":"/v1/check","body":{"images":{"$ref":"request.images"},
                    "videos":{"$ref":"request.videos"},"audios":{"$ref":"request.audios"}}},
                "response":{"status":"succeeded","images":{"$ref":"response.data"}}
            }]}}),
        );
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            store.clone(),
            registry.clone(),
            1,
        );
        let agent = AgentRuntime::new(WorkspaceOps::new(
            db.clone(),
            user.clone(),
            Some(worker.clone()),
        ));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: user.clone(),
            text_replay,
            worker: worker.clone(),
            storage: store.clone(),
            plugin_registry: registry.clone(),
            agent,
            security: SecurityConfig {
                require_auth: false,
                ..SecurityConfig::default()
            },
            rate_limiter: RateLimiter::new(),
        });
        Self {
            app,
            db,
            user,
            store,
            worker,
            registry,
            origin,
            log,
            server,
        }
    }

    async fn put(&self, user: &str, id: &str, kind: &str, mime: &str, raw: &[u8]) -> Value {
        let stored = self
            .store
            .put_bytes(user, id, None, Some(mime), raw)
            .await
            .unwrap();
        repo::create_resource(
            self.db.pool(),
            user,
            CreateResourceInput {
                id: Some(id.into()),
                kind: kind.into(),
                mime_type: mime.into(),
                provider: "local".into(),
                public_url: String::new(),
                object_key: stored.object_key,
                size: stored.size,
                width: 0,
                height: 0,
                duration_ms: 0,
                etag: stored.etag,
            },
        )
        .await
        .unwrap();
        json!({"id":format!("node-{id}"),"storageKey":format!("resource:{id}"),"type":mime,"dataUrl":""})
    }
    fn enable_bucket(&self) {
        r2::save_config(
            self.db.data_dir(),
            ReferenceStorageConfig {
                enabled: true,
                endpoint: self.origin.clone(),
                bucket: "fixtures".into(),
                region: "auto".into(),
                access_key_id: "fixture-access".into(),
                secret_access_key: "fixture-secret".into(),
                public_base_url: String::new(),
            },
        )
        .unwrap();
    }
    fn job(&self, protocol: &str, options: Value) -> Value {
        json!({"type":"canvas_image","operation":"image","clientOperationId":format!("ref-{}",Uuid::new_v4()),
           "prompt":"A scene","model":"fixture","input":{"mode":"image","config":{
           "interfaceType":protocol,"baseUrl":format!("{}/v1",self.origin),"apiKey":"fake-channel","model":"fixture",
           "referenceMediaTransport":options}}})
    }
    async fn submit(&self, body: &Value, expected: StatusCode) -> Value {
        let (status, doc) = request(
            &self.app,
            Method::POST,
            "/api/tasks",
            "",
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, expected, "{doc}");
        doc
    }
    async fn run(&self, body: &Value) -> Value {
        let doc = self.submit(body, StatusCode::OK).await;
        let id = doc["data"]["id"].as_str().unwrap();
        for _ in 0..160 {
            let (_, reply) = request(
                &self.app,
                Method::GET,
                &format!("/api/tasks/{id}"),
                "",
                None,
            )
            .await;
            let task = &reply["data"];
            let text = task.to_string();
            assert!(!text.contains("X-Amz-") && !text.contains("fixture-secret"));
            if task["status"] == "succeeded" {
                return task.clone();
            }
            assert_ne!(task["status"], "failed", "{task}");
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        panic!("worker did not finish");
    }
    async fn finish(self) {
        self.worker.shutdown();
        self.server.abort();
        let path = self.db.data_dir().to_owned();
        self.db.pool().close().await;
        drop(self);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[tokio::test]
async fn web_mask_reaches_both_builtin_and_packaged_edit_protocols() {
    let s = Site::start().await;
    let image = s
        .put(&s.user, "original", "image", "image/png", &png(30))
        .await;
    let mask = s
        .put(&s.user, "mask", "image", "image/png", &png(200))
        .await;
    let foreign = s
        .put("peer", "foreign", "image", "image/png", &png(3))
        .await;
    for protocol in ["openai-images", "openai-image"] {
        let mut job = s.job(protocol, json!({"image":"inline"}));
        job["input"]["referenceImages"] = json!([image]);
        job["input"]["mask"] = mask.clone();
        let saved = s.run(&job).await;
        let raw: Value = serde_json::from_str(saved["inputJson"].as_str().unwrap()).unwrap();
        assert_eq!(raw["mask"]["storageKey"], "resource:mask");
        assert_eq!(raw["referenceImages"].as_array().unwrap().len(), 1);
        assert_eq!(
            s.submit(&job, StatusCode::OK).await["data"]["id"],
            saved["id"]
        );
    }
    s.enable_bucket();
    let mut invalid = s.job("openai-image", json!({"image":"url"}));
    invalid["input"]["referenceImages"] = json!([image]);
    invalid["input"]["mask"] = foreign;
    let denied = s.submit(&invalid, StatusCode::BAD_REQUEST).await;
    assert!(!denied.to_string().contains("foreign"));
    invalid["input"]["mask"] = mask;
    invalid["input"]["config"]["referenceMediaTransport"]["image"] = json!("link");
    let blocked = s.submit(&invalid, StatusCode::BAD_REQUEST).await;
    assert_eq!(blocked["reason"], "reference_media_requires_url");
    assert_eq!(
        blocked["details"]["requiredReferences"],
        json!([{"kind":"image","index":0,"mask":false}])
    );
    invalid["input"]["config"]["referenceMediaTransport"]["image"] = json!("url");
    s.run(&invalid).await;
    {
        let log = s.log.lock().unwrap();
        assert_eq!(log.puts, 1);
        assert_eq!(log.objects.values().next().unwrap().as_ref(), &png(30));
        assert_eq!(log.edits.len(), 3);
        for files in &log.edits {
            assert_eq!(files.len(), 2);
            assert_eq!(files["image"], png(30));
            assert_eq!(files["mask"], png(200));
        }
    }
    s.finish().await;
}

#[tokio::test]
async fn required_positions_cover_all_kinds_then_manual_replacement_is_sent_once() {
    let s = Site::start().await;
    let image = s
        .put(&s.user, "frame", "image", "image/png", &png(42))
        .await;
    let video = s
        .put(&s.user, "clip", "video", "video/mp4", b"ftyp video")
        .await;
    let audio = s
        .put(&s.user, "sound", "audio", "audio/mpeg", b"ID3 audio")
        .await;
    let mut job = s.job(PROTOCOL, json!({}));
    job["input"]["referenceImages"] = json!([image]);
    job["input"]["referenceVideos"] = json!([{"url":"https://media.invalid/first.mp4"},video]);
    job["input"]["referenceAudios"] = json!([audio]);
    let blocked = s.submit(&job, StatusCode::BAD_REQUEST).await;
    assert_eq!(blocked["reason"], "reference_media_requires_url");
    assert_eq!(
        blocked["details"]["requiredReferences"],
        json!([{"kind":"video","index":1,"mask":false},{"kind":"audio","index":0,"mask":false}])
    );
    s.enable_bucket();
    job["input"]["config"]["referenceMediaTransport"] =
        json!({"image":"link","video":"link","audio":"link"});
    job["input"]["mask"] = image.clone();
    let blocked = s.submit(&job, StatusCode::BAD_REQUEST).await;
    assert_eq!(
        blocked["details"]["requiredReferences"],
        json!([
             {"kind":"image","index":0,"mask":false},{"kind":"video","index":1,"mask":false},
             {"kind":"audio","index":0,"mask":false},{"kind":"image","index":0,"mask":true}
        ])
    );
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    assert_eq!(total, 0);
    for (field, index, path) in [
        ("referenceImages", 0, "image.png"),
        ("referenceVideos", 1, "clip.mp4"),
        ("referenceAudios", 0, "sound.wav"),
    ] {
        job["input"][field][index] =
            json!({"url":format!("https://media.invalid/{path}"),"dataUrl":""});
    }
    job["input"]["mask"] = json!({"url":"https://media.invalid/mask.png"});
    s.run(&job).await;
    {
        let log = s.log.lock().unwrap();
        assert_eq!(log.puts, 0);
        assert_eq!(log.requests.len(), 1);
        let req = &log.requests[0];
        assert_eq!(req["images"][0]["url"], "https://media.invalid/image.png");
        assert_eq!(req["images"][1]["role"], "mask");
        assert_eq!(req["videos"][1]["value"], "https://media.invalid/clip.mp4");
        assert_eq!(req["audios"][0]["value"], "https://media.invalid/sound.wav");
        assert!(!req.to_string().contains("base64"));
    }
    s.finish().await;
}

#[tokio::test]
async fn explicit_inline_and_automatic_object_links_preserve_originals() {
    let s = Site::start().await;
    s.enable_bucket();
    let image = s
        .put(&s.user, "frame", "image", "image/png", &png(33))
        .await;
    let video = s
        .put(&s.user, "clip", "video", "video/mp4", b"video-bytes")
        .await;
    let audio = s
        .put(&s.user, "sound", "audio", "audio/mpeg", b"audio-bytes")
        .await;
    let mut job = s.job(PROTOCOL, json!({"video":"inline","audio":"inline"}));
    job["input"]["referenceImages"] = json!([image]);
    job["input"]["referenceVideos"] = json!([video]);
    job["input"]["referenceAudios"] = json!([audio]);
    s.run(&job).await;
    {
        let log = s.log.lock().unwrap();
        assert_eq!(log.puts, 0);
        let call = &log.requests[0];
        assert_eq!(
            call["videos"][0]["url"],
            format!("data:video/mp4;base64,{}", STANDARD.encode(b"video-bytes"))
        );
        assert_eq!(
            call["audios"][0]["url"],
            format!("data:audio/mpeg;base64,{}", STANDARD.encode(b"audio-bytes"))
        );
    }
    job["clientOperationId"] = json!("more-refs");
    job["input"]["config"]["referenceMediaTransport"] = json!({"image":"url","audio":"auto"});
    let task = s.run(&job).await;
    let raw = repo::get_task(s.db.pool(), &s.user, task["id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(!raw.input_json.contains("X-Amz-") && !raw.result_json.contains("X-Amz-"));
    for id in ["frame", "clip", "sound"] {
        let row = repo::get_resource(s.db.pool(), &s.user, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.provider, "local");
        assert_eq!(
            s.store.read_bytes(&row.object_key).await.unwrap().len(),
            row.size as usize
        );
    }
    {
        let log = s.log.lock().unwrap();
        assert_eq!((log.puts, log.reads), (3, 3));
        for group in ["images", "videos", "audios"] {
            let url = log.requests[1][group][0]["url"].as_str().unwrap();
            assert!(
                url.starts_with(&s.origin)
                    && url.contains("/beeftv/references/")
                    && url.contains("X-Amz-Signature")
            );
        }
        assert!(log.objects.values().any(|v| v == b"video-bytes".as_slice()));
        assert!(log.objects.values().any(|v| v == b"audio-bytes".as_slice()));
    }
    s.finish().await;
}

#[tokio::test]
async fn ark_special_case_is_checked_without_dispatch() {
    let s = Site::start().await;
    let video = s
        .put(&s.user, "clip", "video", "video/mp4", b"synthetic")
        .await;
    let mut request = json!({"mode":"video","config":{"baseUrl":"https://ark.ap-southeast.bytepluses.com/api/v3",
        "interfaceType":"volcengine-ark-video","model":"fixture","referenceMediaTransport":{}},
        "referenceImages":[{"dataUrl":"data:image/png;base64,YQ=="}],"referenceAudios":[{"url":"data:audio/wav;base64,Yg=="}],
        "referenceVideos":[video]});
    let admit = async |input: &Value| {
        references::admit(
            &s.db,
            &s.registry,
            &s.user,
            "canvas_video",
            "",
            "fixture",
            input,
        )
        .await
    };
    let err = admit(&request).await.unwrap_err();
    assert_eq!(
        err.to_envelope().reason,
        Some(beeftv_core::ErrorReason::Custom(
            "reference_media_requires_url".into()
        ))
    );
    assert_eq!(
        json!(err.to_envelope())["details"]["requiredReferences"],
        json!([{"kind":"video","index":0,"mask":false}])
    );
    request["config"]["referenceMediaTransport"] = json!({"video":"inline"});
    assert_eq!(
        json!(admit(&request).await.unwrap_err().to_envelope())["reason"],
        "invalid_reference_transport"
    );
    request["config"]["referenceMediaTransport"] = json!({"video":"auto"});
    request["referenceVideos"] = json!([{"url":"asset://asset-1"}]);
    admit(&request).await.unwrap();
    request["referenceVideos"] = json!([{"url":"https://cdn.invalid/first.mp4"}]);
    admit(&request).await.unwrap();
    request["config"]["baseUrl"] = json!("https://ark.cn-beijing.volces.com/api/v3");
    request["referenceVideos"] = json!([video]);
    admit(&request).await.unwrap();
    s.finish().await;
}
