#[path = "ark_private_assets/control.rs"]
mod control;
#[allow(dead_code)]
mod support;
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
use beeftv_db::{Database, DbConfig, repo, repo_ark_private_assets as ark};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_hosted_task_worker},
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::{register, request};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

const SETTINGS: &str = "/api/settings/ark-private-assets";
const CONTROL: &str = "CANVAS_ARK_PRIVATE_ASSET_API_BASE_URL";
const PUBLIC: &str = "CANVAS_PUBLIC_BASE_URL";
const AK: &str = "fake-iam-access";
const SK: &str = "fake-iam-secret";
const MP4: &[u8] = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom\x00\x00\x00\x08mdat";

struct Site {
    db: Database,
    router: Router,
    worker: TaskWorkerHandle,
    admin: String,
    user: String,
    root: String,
}
impl Site {
    async fn start(db: &Database, root: &str, existing: Option<(String, String)>) -> Self {
        let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap();
        let replay = TextReplayHub::new();
        let storage = LocalResourceStore::from_data_dir(db.data_dir());
        let registry = PluginRegistry::with_builtins();
        assert!(registry.load_from_dir("../../../plugin-packages") > 0);
        let worker = spawn_hosted_task_worker(
            db.clone(),
            replay.clone(),
            storage.clone(),
            registry.clone(),
            3,
        );
        let agent = AgentRuntime::new(WorkspaceOps::new(
            db.clone(),
            workspace.id.clone(),
            Some(worker.clone()),
        ));
        let router = build_router(AppState {
            db: db.clone(),
            workspace_id: workspace.id,
            text_replay: replay,
            storage,
            worker: worker.clone(),
            plugin_registry: registry,
            agent,
            security: SecurityConfig {
                require_auth: true,
                ..Default::default()
            },
            rate_limiter: RateLimiter::new(),
        });
        let (admin, user) = if let Some(tokens) = existing {
            tokens
        } else {
            let a = register(&router, "adminark").await;
            let b = register(&router, "peerark").await;
            (a, b)
        };
        Self {
            db: db.clone(),
            router,
            worker,
            admin,
            user,
            root: root.to_owned(),
        }
    }
    async fn setting(&self, enabled: bool, ak: &str, sk: &str) -> Value {
        let (code,v)=request(&self.router,Method::PUT,SETTINGS,&self.admin,Some(json!({
            "enabled":enabled,"region":"ap-southeast","projectName":"creative","accessKeyId":ak,"accessKeySecret":sk
        }))).await;
        assert_eq!(code, StatusCode::OK, "{v}");
        assert!(!v.to_string().contains(SK));
        v["data"]["setting"].clone()
    }
    async fn upload(&self, token: &str, kind: &str, raw: &[u8]) -> String {
        let (ext, mime) = match kind {
            "video" => ("mp4", "video/mp4"),
            "audio" => ("wav", "audio/wav"),
            _ => ("png", "image/png"),
        };
        let mut data=format!("--TEST\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sample.{ext}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
        data.extend_from_slice(raw);
        data.extend_from_slice(format!("\r\n--TEST\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n--TEST--\r\n").as_bytes());
        let res = self
            .router
            .clone()
            .oneshot(
                Request::post("/api/resources")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "multipart/form-data; boundary=TEST")
                    .body(Body::from(data))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"]["resource"]["id"].as_str().unwrap().to_owned()
    }
    async fn sync(&self, token: &str, id: &str) -> (StatusCode, Value) {
        request(
            &self.router,
            Method::POST,
            &format!("/api/resources/{id}/ark-private-asset"),
            token,
            None,
        )
        .await
    }
    async fn enqueue(
        &self,
        token: &str,
        protocol: &str,
        images: Vec<Value>,
        video: Option<&str>,
        audio: Option<&str>,
        upload: bool,
    ) -> String {
        let reference = |id: &str| json!({"storageKey":format!("resource:{id}")});
        let (status,v)=request(&self.router,Method::POST,"/api/tasks",token,Some(json!({
           "type":"canvas_video","operation":"text_to_video","model":"ark-test::fixture","prompt":"A landscape",
           "input":{"mode":"video","config":{"channelId":"ark-test","model":"fixture","interfaceType":protocol,
              "videoArkPrivateAssetUpload":upload.to_string(),"baseUrl":self.root,"apiKey":"fake-model-key"},
              "referenceImages":images,"referenceVideos":video.map(reference).into_iter().collect::<Vec<_>>(),
              "referenceAudios":audio.map(reference).into_iter().collect::<Vec<_>>()}
        }))).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["data"]["id"].as_str().unwrap().to_owned()
    }
    async fn wait(&self, token: &str, id: &str) -> Value {
        let path = format!("/api/tasks/{id}");
        for _ in 0..160 {
            let (status, v) = request(&self.router, Method::GET, &path, token, None).await;
            assert_eq!(status, StatusCode::OK);
            let task = &v["data"];
            if matches!(
                task["status"].as_str(),
                Some("failed" | "succeeded" | "cancelled")
            ) {
                assert!(!task.to_string().contains(SK));
                assert!(!task.to_string().contains("ticket="));
                return task.clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("task not terminal");
    }
}

fn media(id: &str) -> Value {
    json!({"storageKey":format!("resource:{id}")})
}
fn png() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(64, 64)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}
async fn bind(key: &str) -> TcpListener {
    let origin = std::env::var(key).unwrap();
    let addr: std::net::SocketAddr = origin.strip_prefix("http://").unwrap().parse().unwrap();
    assert!(addr.ip().is_loopback() && addr.port() > 0);
    TcpListener::bind(addr).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ark_end_to_end() {
    if std::env::var("BEEFTV_TEST_ARK_ISOLATED").as_deref() != Ok("1") {
        let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (control, public) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        drop((a, b));
        let out = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ark_end_to_end", "--nocapture"])
            .env("BEEFTV_TEST_ARK_ISOLATED", "1")
            .env(CONTROL, format!("http://{control}"))
            .env(PUBLIC, format!("http://{public}"))
            .env("NO_PROXY", "*")
            .env("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let upstream = bind(CONTROL).await;
    let public = bind(PUBLIC).await;
    let root = std::env::var(CONTROL).unwrap();
    let dir = std::env::temp_dir().join(format!("beeftv-ark-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let f = Site::start(&db, &root, None).await;
    let app = f.router.clone();
    let server = tokio::spawn(async move {
        axum::serve(public, app).await.unwrap();
    });
    let fake = Arc::new(control::Mock::default());
    let mock = control::api(fake.clone());
    let upstream = tokio::spawn(async move {
        axum::serve(upstream, mock).await.unwrap();
    });
    let (a, b) = (&f.admin, &f.user);
    let image = f.upload(a, "image", &png()).await;
    let peer = f.upload(b, "image", &png()).await;
    assert_eq!(
        request(&f.router, Method::GET, SETTINGS, b, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &f.router,
            Method::PUT,
            SETTINGS,
            b,
            Some(json!({"enabled":false}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.sync(a, &image).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(fake.count(), 0);
    let view = f.setting(true, AK, SK).await;
    assert_eq!(view["hasAccessKeySecret"], true);
    assert_eq!(view["region"], "ap-southeast-1");
    let stored = ark::settings(f.db.pool())
        .await
        .unwrap()
        .unwrap()
        .value_json;
    assert!(!stored.contains(SK) && stored.contains("enc:v1:"));
    assert_eq!(f.sync(b, &image).await.0, StatusCode::NOT_FOUND);
    assert_eq!(f.sync(a, &peer).await.0, StatusCode::NOT_FOUND);
    assert_eq!(fake.count(), 0);
    let (first, second) = tokio::join!(f.sync(a, &image), f.sync(a, &image));
    for (status, data) in [first, second] {
        assert_eq!(status, StatusCode::OK, "{data}");
        assert_eq!(data["data"]["sync"]["status"], "active");
    }
    assert_eq!(fake.count(), 1);
    assert_eq!(fake.fallback.load(Ordering::SeqCst), 1);
    assert_eq!(f.sync(b, &peer).await.0, StatusCode::OK);
    assert_eq!(fake.count(), 2);
    assert_eq!(fake.groups.load(Ordering::SeqCst), 2);
    fake.verify_expired().await;

    let video = f.upload(a, "video", MP4).await;
    let audio=f.upload(a,"audio",b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0\0\0\0\0").await;
    let task = f
        .enqueue(
            a,
            "volcengine-ark-video",
            vec![media(&image)],
            Some(&video),
            Some(&audio),
            true,
        )
        .await;
    let done = f.wait(a, &task).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(fake.count(), 4);
    let content = fake.latest();
    assert_eq!(content[1]["image_url"]["url"], "asset://asset-1");
    assert_eq!(content[2]["video_url"]["url"], "asset://asset-3");
    assert_eq!(content[3]["audio_url"]["url"], "asset://asset-4");
    assert!(!content.to_string().contains("data:"));
    assert_eq!(fake.groups.load(Ordering::SeqCst), 2);
    let task = f
        .enqueue(
            a,
            "volcengine-ark-agent-plan-video",
            vec![media(&image)],
            None,
            None,
            false,
        )
        .await;
    let done = f.wait(a, &task).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert!(
        fake.latest()[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert_eq!(fake.count(), 4);

    let next = f.upload(a, "image", &png()).await;
    fake.reject.store(true, Ordering::SeqCst);
    let before = fake.videos.load(Ordering::SeqCst);
    let task = f
        .enqueue(
            a,
            "volcengine-ark-video",
            vec![media(&next)],
            None,
            None,
            true,
        )
        .await;
    let denied = f.wait(a, &task).await;
    assert_eq!(denied["status"], "failed", "{denied}");
    assert!(denied["error"].as_str().unwrap().contains("审核失败"));
    assert_eq!(f.sync(a, &next).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(fake.count(), 5);
    assert_eq!(fake.videos.load(Ordering::SeqCst), before);

    let another = f.upload(a, "image", &png()).await;
    fake.fail_poll.store(true, Ordering::SeqCst);
    let (status, v) = f.sync(a, &another).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    assert!(!v.to_string().contains(SK));
    assert_eq!(f.sync(a, &another).await.0, StatusCode::OK);
    assert_eq!(fake.count(), 6);

    f.setting(true, "fake-iam-other", "fake-iam-other-credential")
        .await;
    assert_eq!(f.sync(a, &image).await.0, StatusCode::OK);
    assert_eq!(fake.count(), 7);
    f.setting(true, AK, SK).await;
    assert_eq!(f.sync(a, &image).await.0, StatusCode::OK);
    assert_eq!(fake.count(), 7);
    let rejected = f
        .enqueue(
            b,
            "volcengine-ark-video",
            vec![json!({"url":"asset://asset-1"})],
            None,
            None,
            true,
        )
        .await;
    assert_eq!(f.wait(b, &rejected).await["status"], "failed");
    let explicit = f
        .enqueue(
            a,
            "volcengine-ark-video",
            vec![json!({"url":"asset://asset-1"})],
            None,
            None,
            true,
        )
        .await;
    assert_eq!(f.wait(a, &explicit).await["status"], "succeeded");
    assert_eq!(fake.latest()[1]["image_url"]["url"], "asset://asset-1");
    f.setting(false, AK, "").await;
    let task = f
        .enqueue(
            a,
            "volcengine-ark-video",
            vec![media(&image)],
            None,
            None,
            true,
        )
        .await;
    assert_eq!(f.wait(a, &task).await["status"], "succeeded");
    assert!(
        fake.latest()[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:")
    );
    assert_eq!(fake.count(), 7);
    f.setting(true, AK, "").await;
    fake.hold.store(true, Ordering::SeqCst);
    let last = f.upload(a, "image", &png()).await;
    let job = f
        .enqueue(
            a,
            "volcengine-ark-agent-plan-video",
            vec![media(&last)],
            None,
            None,
            true,
        )
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !fake.holding.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let videos = fake.videos.load(Ordering::SeqCst);
    f.worker.shutdown();
    tokio::time::sleep(Duration::from_millis(180)).await;
    fake.hold.store(false, Ordering::SeqCst);
    let restarted = Site::start(&db, &root, Some((a.clone(), b.clone()))).await;
    let complete = restarted.wait(a, &job).await;
    assert_eq!(complete["status"], "succeeded", "{complete}");
    assert_eq!(complete["attempts"], 2);
    assert_eq!(fake.videos.load(Ordering::SeqCst), videos + 1);
    assert_eq!(fake.count(), 8);
    restarted.worker.shutdown();
    server.abort();
    upstream.abort();
}
