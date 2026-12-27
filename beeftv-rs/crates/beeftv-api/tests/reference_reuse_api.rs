//! Exercise URL reference delivery through the real task queue. The provider observes
//! the URL without downloading it, so every bucket read below is a backend check.
#[allow(dead_code)]
mod support;

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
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
    client::SafeHttpClient,
    plugin_runtime::{PluginRegistry, ProtocolEngine, ProtocolPlugin, ProtocolPluginManifest},
    plugin_v2::parse_v2_manifest_providers,
};
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

fn png(color: u8) -> Vec<u8> {
    let frame = image::GrayImage::from_pixel(2, 2, image::Luma([color]));
    let mut bytes = Cursor::new(vec![]);
    frame.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

#[derive(Default)]
struct Counts {
    objects: HashMap<String, Bytes>,
    puts: usize,
    put_bytes: usize,
    checks: usize,
    gets: usize,
    get_bytes: usize,
    heads: usize,
    misses: usize,
    models: usize,
    signed_links: usize,
    dates: HashSet<String>,
    conditional: usize,
    deletes: usize,
    deny_absent: bool,
    head_error: Option<StatusCode>,
    bad_delivery: bool,
}

#[derive(Clone)]
struct Bucket {
    origin: String,
    counts: Arc<Mutex<Counts>>,
}

fn validator(raw: &[u8]) -> String {
    format!("\"{}\"", &hex::encode(Sha256::digest(raw))[..32])
}

async fn save(State(s): State<Bucket>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let hash = hex::encode(Sha256::digest(&body));
    assert!(uri.path().ends_with(&hash));
    assert_eq!(headers["x-amz-content-sha256"], hash);
    assert_eq!(headers["x-amz-meta-beeftv-sha256"], hash);
    assert!(
        headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("AWS4-HMAC-SHA256 ")
    );
    let mut c = s.counts.lock().unwrap();
    let etag = validator(&body);
    c.puts += 1;
    c.put_bytes += body.len();
    if headers.get("if-none-match").is_some_and(|v| v == "*") {
        c.conditional += 1;
        if c.objects.contains_key(uri.path()) {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
    }
    c.objects.insert(uri.path().into(), body);
    ([("etag", etag)], "").into_response()
}

async fn read(State(s): State<Bucket>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    assert!(
        uri.query().is_some_and(|q| q.contains("X-Amz-Signature="))
            || headers.contains_key("authorization")
    );
    let mut c = s.counts.lock().unwrap();
    let head = method == Method::HEAD;
    let range = headers.contains_key("range");
    if head {
        c.heads += 1;
        if let Some(code) = c.head_error {
            return code.into_response();
        }
    } else if range {
        assert_eq!(headers["range"], "bytes=0-511");
        c.checks += 1;
        if c.bad_delivery {
            return StatusCode::BAD_GATEWAY.into_response();
        }
    } else {
        c.gets += 1;
    }
    let Some(raw) = c.objects.get(uri.path()).cloned() else {
        c.misses += 1;
        if c.deny_absent {
            return StatusCode::FORBIDDEN.into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::builder()
        .header("etag", validator(&raw))
        .header(
            "x-amz-meta-beeftv-sha256",
            hex::encode(Sha256::digest(&raw)),
        )
        .header("content-type", "image/png");
    let size = raw.len();
    let data = if head {
        Bytes::new()
    } else if range {
        let n = size.min(512);
        response = response
            .status(206)
            .header("content-range", format!("bytes 0-{}/{size}", n - 1));
        raw.slice(..n)
    } else {
        raw
    };
    c.get_bytes += data.len();
    response
        .header("content-length", if head { size } else { data.len() })
        .body(data.into())
        .unwrap()
}

async fn cdn(State(s): State<Bucket>, uri: Uri, headers: HeaderMap) -> Response {
    assert!(!headers.contains_key("authorization") && uri.query().is_none());
    assert_eq!(headers["range"], "bytes=0-511");
    let key = uri.path().strip_prefix("/cdn/").unwrap();
    let mut c = s.counts.lock().unwrap();
    let raw = &c.objects[&format!("/prefix/fixtures/{key}")];
    let len = raw.len();
    let part = raw.slice(..512);
    c.get_bytes += part.len();
    c.checks += 1;
    Response::builder()
        .status(206)
        .header("content-range", format!("bytes 0-511/{len}"))
        .body(part.into())
        .unwrap()
}

async fn remove(State(s): State<Bucket>, uri: Uri, headers: HeaderMap) -> StatusCode {
    assert!(headers.contains_key("authorization"));
    let mut c = s.counts.lock().unwrap();
    c.deletes += 1;
    if c.objects.remove(uri.path()).is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn generate(State(s): State<Bucket>, Json(input): Json<Value>) -> Response {
    let url = Url::parse(input["images"][0]["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.origin().ascii_serialization(), s.origin);
    assert!(url.path().contains("/beeftv/references/"));
    let mut c = s.counts.lock().unwrap();
    assert!(
        url.query_pairs()
            .any(|(k, v)| k == "X-Amz-Signature" && v.len() == 64)
    );
    assert!(
        url.query_pairs()
            .any(|(k, v)| k == "X-Amz-Expires" && v == "3600")
    );
    c.signed_links += 1;
    c.models += 1;
    c.dates.insert(
        url.query_pairs()
            .find(|(k, _)| k == "X-Amz-Date")
            .unwrap()
            .1
            .into_owned(),
    );
    if !c.objects.contains_key(url.path()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":{"message":"reference image not found"}})),
        )
            .into_response();
    }
    Json(json!({"data":[{"b64_json":STANDARD.encode(png(7))}]})).into_response()
}

const CHANNEL: &str = "reference-reuse-fixture";

fn registry() -> PluginRegistry {
    let registry = PluginRegistry::with_builtins();
    let doc = json!({"apiVersion":"beeftv.plugin/v2","name":"Reference reuse fixture",
    "contributes":{"providers":[{
        "id":CHANNEL,"capabilities":["image"],"requiresPublicMediaUrls":true,
        "mediaTransport":{"image":"url"},
        "create":{"method":"POST","path":"/v1/render","body":{"images":{"$ref":"request.images"}}},
        "response":{"status":"succeeded","images":{"$ref":"response.data"}}
    }]}});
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
    registry
}

struct Site {
    app: Router,
    db: Database,
    user: String,
    storage: LocalResourceStore,
    bucket: Bucket,
    server: tokio::task::JoinHandle<()>,
    worker: TaskWorkerHandle,
    peak: AtomicUsize,
}

impl Site {
    async fn start(workers: usize) -> Self {
        let addr = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bucket = Bucket {
            origin: format!("http://{}", addr.local_addr().unwrap()),
            counts: Default::default(),
        };
        let router = Router::new()
            .route("/v1/render", post(generate))
            .route(
                "/prefix/{bucket}/beeftv/references/{*key}",
                put(save).get(read),
            )
            .route("/cdn/beeftv/references/{*key}", axum::routing::get(cdn))
            .route(
                "/{bucket}/beeftv/references/{*key}",
                put(save).get(read).delete(remove),
            )
            .with_state(bucket.clone());
        let server = tokio::spawn(async move {
            axum::serve(addr, router).await.unwrap();
        });
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join(".local/project-workbench-debug/eff10-reference-tests")
            .join(Uuid::new_v4().to_string());
        let db = Database::open(&DbConfig::from_data_dir(&dir))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let user = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let storage = LocalResourceStore::from_data_dir(&dir);
        let text_replay = TextReplayHub::new();
        let plugin_registry = registry();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            workers,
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
            storage: storage.clone(),
            worker: worker.clone(),
            plugin_registry,
            agent,
            security: SecurityConfig {
                require_auth: false,
                ..SecurityConfig::default()
            },
            rate_limiter: RateLimiter::new(),
        });
        r2::save_config(
            db.data_dir(),
            ReferenceStorageConfig {
                enabled: true,
                endpoint: bucket.origin.clone(),
                bucket: "fixtures".into(),
                region: "auto".into(),
                access_key_id: "fixture-access".into(),
                secret_access_key: "fixture-secret".into(),
                public_base_url: String::new(),
            },
        )
        .unwrap();
        Self {
            app,
            db,
            user,
            storage,
            bucket,
            worker,
            server,
            peak: AtomicUsize::new(0),
        }
    }

    async fn add_source(&self, user: &str, id: &str, raw: &[u8]) -> String {
        let stored = self
            .storage
            .put_bytes(user, id, None, Some("image/png"), raw)
            .await
            .unwrap();
        repo::create_resource(
            self.db.pool(),
            user,
            CreateResourceInput {
                id: Some(id.into()),
                kind: "image".into(),
                mime_type: "image/png".into(),
                provider: "local".into(),
                public_url: String::new(),
                object_key: stored.object_key.clone(),
                size: stored.size,
                width: 2,
                height: 2,
                duration_ms: 0,
                etag: stored.etag,
            },
        )
        .await
        .unwrap();
        stored.object_key
    }

    fn job(&self, index: usize, id: &str) -> Value {
        json!({"type":"canvas_image","operation":"image","clientOperationId":format!("reference-reuse-{index}"),
        "prompt":"A scene","model":"fixture","input":{
            "mode":"image","config":{"interfaceType":CHANNEL,
                "baseUrl":format!("{}/v1",self.bucket.origin),"apiKey":"fake-channel","model":"fixture",
                "referenceMediaTransport":{"image":"url"}},
            "referenceImages":[{"id":"node","storageKey":format!("resource:{id}"),"type":"image/png","dataUrl":""}]
        }})
    }

    async fn execute(&self, job: Value) -> Value {
        let start = Instant::now();
        let (code, body) =
            support::request(&self.app, Method::POST, "/api/tasks", "", Some(job)).await;
        assert_eq!(code, StatusCode::OK, "{}", body["msg"]);
        let id = body["data"]["id"].as_str().unwrap();
        let path = format!("/api/tasks/{id}");
        loop {
            self.peak
                .fetch_max(self.worker.active_tasks(), Ordering::Relaxed);
            let (status, receipt) = support::request(&self.app, Method::GET, &path, "", None).await;
            assert_eq!(status, 200);
            let task = &receipt["data"];
            match task["status"].as_str().unwrap() {
                "succeeded" | "failed" => return task.clone(),
                "queued" | "running" => {}
                _ => panic!("task failed: {} {}", task["errorCode"], task["error"]),
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }

    async fn run(&self, index: usize) -> (String, u64) {
        let start = Instant::now();
        let task = self.execute(self.job(index, "frame")).await;
        assert_eq!(
            task["status"], "succeeded",
            "{} {}",
            task["errorCode"], task["error"]
        );
        (
            task["id"].as_str().unwrap().to_owned(),
            start.elapsed().as_micros() as u64,
        )
    }

    async fn finish(self) {
        self.worker.shutdown();
        self.server.abort();
        // Task status is durable before the worker's independent JPEG job finishes.
        // Only generated images have UUID keys in this fixture.
        for row in repo::list_resources(self.db.pool(), &self.user, Some("image"), 500)
            .await
            .unwrap()
        {
            if Uuid::parse_str(&row.id).is_ok() {
                beeftv_tasks::delivery::preview::get(&self.db, &self.storage, &row)
                    .await
                    .unwrap();
            }
        }
        let dir = self.db.data_dir().to_owned();
        self.db.pool().close().await;
        drop(self);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let file = DbConfig::from_data_dir(&dir).db_path();
            // Windows may retain SQLite's file handle until its worker thread exits.
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0)
                        .open(&file)
                    {
                        Ok(_) => break,
                        Err(e) if e.raw_os_error() == Some(32) => {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        Err(e) => panic!("cannot check fixture database: {e}"),
                    }
                }
            })
            .await
            .expect("fixture database still in use");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

async fn sample(tasks: usize, workers: usize) {
    let site = Site::start(workers).await;
    let raw = png(33);
    assert_eq!(raw.len(), 74);
    let original = site.add_source(&site.user, "frame", &raw).await;
    let start = Instant::now();
    let jobs = stream::iter(0..tasks)
        .map(|i| site.run(i))
        .buffer_unordered(workers)
        .collect::<Vec<_>>()
        .await;
    let elapsed = start.elapsed();
    assert_eq!(
        jobs.iter().map(|j| &j.0).collect::<HashSet<_>>().len(),
        tasks
    );
    let mut times: Vec<_> = jobs.iter().map(|j| j.1).collect();
    times.sort_unstable();
    let leaked:i64=sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE input_json LIKE '%X-Amz-%' OR result_json LIKE '%X-Amz-%'")
        .fetch_one(site.db.pool()).await.unwrap();
    assert_eq!(leaked, 0);
    assert_eq!(site.storage.read_bytes(&original).await.unwrap(), raw);
    {
        let c = site.bucket.counts.lock().unwrap();
        assert_eq!(c.models, tasks);
        assert_eq!(c.signed_links, tasks);
        assert_eq!(c.objects.len(), 1);
        assert_eq!(c.objects.values().next().unwrap().as_ref(), &raw);
        assert_eq!((c.puts, c.heads, c.checks, c.gets), (1, 1, 1, 0));
        assert_eq!((c.put_bytes, c.get_bytes), (raw.len(), raw.len()));
        let peak = site.peak.load(Ordering::Relaxed);
        assert!(peak <= workers);
        println!(
            "reference_reuse {}",
            json!({
                "workers":workers,"active_peak":peak,"tasks":tasks,"source_bytes":raw.len(),"objects":c.objects.len(),
                "puts":c.puts,"uploaded_bytes":c.put_bytes,"range_gets":c.checks,"full_gets":c.gets,
                "heads":c.heads,"missing":c.misses,"read_bytes":c.get_bytes,"model_calls":c.models,
                "signed_links":c.signed_links,"total_us":elapsed.as_micros(),"first_completion_us":jobs[0].1,
                "p50_us":times[(tasks-1)/2],"p95_us":times[(tasks*95).div_ceil(100)-1],
            })
        );
    }
    site.finish().await;
}

#[tokio::test]
async fn one_hundred_independent_jobs_reference_the_same_local_file() {
    sample(100, 1).await;
}

#[tokio::test]
async fn simultaneous_jobs_reference_the_same_local_file() {
    sample(12, 4).await;
}

#[tokio::test]
async fn concurrent_cold_failure_and_prefixed_distribution_recovery() {
    let s = Site::start(1).await;
    let raw = vec![0x42; 512 * 1024 + 1];
    let key = s.add_source(&s.user, "large", &raw).await;
    let mut cfg = r2::load_config(s.db.data_dir()).unwrap();
    cfg.endpoint = format!("{}/prefix", s.bucket.origin);
    cfg.public_base_url = format!("{}/cdn", s.bucket.origin);
    let client = SafeHttpClient::from_env().unwrap();
    let prepare = || {
        r2::prepare_reference(
            &client,
            &cfg,
            &s.storage,
            r2::ReferenceSource {
                owner: &s.user,
                resource_id: "large",
                object_key: &key,
                content_type: "image/png",
                size: raw.len() as i64,
                etag: "",
            },
        )
    };
    s.bucket.counts.lock().unwrap().head_error = Some(StatusCode::SERVICE_UNAVAILABLE);
    let unavailable = futures::future::join_all((0..16).map(|_| prepare())).await;
    assert!(unavailable.iter().all(Result::is_err));
    {
        let mut c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.checks), (1, 0, 0));
        c.head_error = None;
    }
    let recovered = futures::future::join_all((0..16).map(|_| prepare())).await;
    for link in recovered {
        let (url, _) = link.unwrap();
        assert!(url.starts_with(&format!("{}/beeftv/references/", cfg.public_base_url)));
        assert!(!url.contains('?'));
    }
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.checks, c.gets), (2, 1, 1, 0));
        assert_eq!((c.put_bytes, c.get_bytes), (raw.len(), 512));
    }
    s.finish().await;
}

#[tokio::test]
async fn active_delete_then_external_loss_repair_only_on_the_next_distinct_request() {
    let s = Site::start(1).await;
    let raw = png(33);
    let original = s.add_source(&s.user, "frame", &raw).await;
    s.run(0).await;
    let path = s
        .bucket
        .counts
        .lock()
        .unwrap()
        .objects
        .keys()
        .next()
        .unwrap()
        .clone();
    let cfg = r2::load_config(s.db.data_dir()).unwrap();
    r2::delete_object(
        &SafeHttpClient::from_env().unwrap(),
        &cfg,
        path.strip_prefix("/fixtures/").unwrap(),
    )
    .await
    .unwrap();
    s.run(1).await;
    {
        let mut c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.deletes, c.puts, c.models), (1, 2, 2));
        // An out-of-band bucket deletion is initially invisible to the service.
        c.objects.remove(&path).unwrap();
    }
    let failed = s.execute(s.job(2, "frame")).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(s.execute(s.job(2, "frame")).await["id"], failed["id"]);
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.models), (2, 2, 3));
    }
    s.run(3).await;
    s.run(4).await;
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.checks, c.models), (3, 3, 3, 5));
        assert_eq!(c.objects[&path].as_ref(), raw);
    }
    assert_eq!(s.storage.read_bytes(&original).await.unwrap(), raw);
    s.finish().await;
}

#[tokio::test]
async fn same_content_shares_within_owner_only_and_never_authorizes_a_lost_original() {
    let s = Site::start(1).await;
    let raw = png(33);
    let original = s.add_source(&s.user, "frame", &raw).await;
    s.add_source(&s.user, "copy", &raw).await;
    let other = s.add_source("other-owner", "foreign", &raw).await;
    s.run(0).await;
    assert_eq!(s.execute(s.job(1, "copy")).await["status"], "succeeded");
    let rejected = support::request(
        &s.app,
        Method::POST,
        "/api/tasks",
        "",
        Some(s.job(2, "foreign")),
    )
    .await;
    assert_eq!(rejected.0, StatusCode::BAD_REQUEST);
    let config = r2::load_config(s.db.data_dir()).unwrap();
    let client = SafeHttpClient::from_env().unwrap();
    let source = |owner| r2::ReferenceSource {
        owner,
        resource_id: "foreign",
        object_key: &other,
        content_type: "image/png",
        size: raw.len() as i64,
        etag: "",
    };
    assert!(
        r2::prepare_reference(&client, &config, &s.storage, source(&s.user))
            .await
            .is_err()
    );
    assert_eq!(s.bucket.counts.lock().unwrap().puts, 1);
    let (foreign, _) = r2::prepare_reference(&client, &config, &s.storage, source("other-owner"))
        .await
        .unwrap();
    let path = Url::parse(&foreign).unwrap().path().to_owned();
    assert!(!path.contains("other-owner"));
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!(c.objects.len(), 2);
        assert!(c.objects.contains_key(&path));
    }
    s.storage.delete_object(&original).await.unwrap();
    assert_eq!(s.execute(s.job(3, "frame")).await["status"], "failed");
    assert_eq!(s.bucket.counts.lock().unwrap().models, 2);
    let changed = png(41);
    assert_eq!(raw.len(), changed.len());
    s.storage
        .put_bytes(&s.user, "frame", None, Some("image/png"), &changed)
        .await
        .unwrap();
    s.run(4).await;
    assert_eq!(s.storage.read_bytes(&original).await.unwrap(), changed);
    // Same resource and byte length; a replacement file must not inherit a
    // previously calculated digest, even if its database ETag stayed put.
    tokio::time::sleep(Duration::from_millis(20)).await;
    s.storage
        .put_bytes(&s.user, "frame", None, Some("image/png"), &raw)
        .await
        .unwrap();
    s.run(5).await;
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.puts, c.models), (3, 4));
        assert!(c.objects.values().any(|data| data.as_ref() == changed));
    }
    s.finish().await;
}

#[tokio::test]
async fn changed_configuration_is_separate_and_restoring_a_bucket_revalidates_without_upload() {
    let s = Site::start(1).await;
    let raw = png(33);
    s.add_source(&s.user, "frame", &raw).await;
    s.run(0).await;
    tokio::time::sleep(Duration::from_millis(1050)).await;
    s.run(1).await;
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.dates.len(), c.heads, c.puts, c.checks), (2, 1, 1, 1));
    }
    let config = r2::load_config(s.db.data_dir()).unwrap();
    let mut other = config.clone();
    other.bucket = "alternate".into();
    r2::save_config(s.db.data_dir(), other).unwrap();
    s.run(2).await;
    r2::save_config(s.db.data_dir(), config.clone()).unwrap();
    s.run(3).await;
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!(
            (c.objects.len(), c.heads, c.puts, c.checks, c.gets),
            (2, 3, 2, 3, 0)
        );
        assert!(c.objects.keys().any(|k| k.starts_with("/alternate/")));
    }
    // Same-length corruption under the old key cannot be served as a hit
    // once the receipt is invalidated.
    let key = s
        .bucket
        .counts
        .lock()
        .unwrap()
        .objects
        .keys()
        .find(|k| k.starts_with("/fixtures/"))
        .unwrap()
        .clone();
    s.bucket
        .counts
        .lock()
        .unwrap()
        .objects
        .insert(key.clone(), png(2).into());
    r2::save_config(s.db.data_dir(), config).unwrap();
    s.run(4).await;
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.objects.len(), c.puts, c.models), (2, 3, 5));
        assert_eq!(c.objects[&key].as_ref(), raw);
    }
    s.finish().await;
}

#[tokio::test]
async fn denied_listing_is_conditional_and_transient_or_distribution_errors_do_not_replay() {
    let s = Site::start(1).await;
    s.add_source(&s.user, "frame", &png(33)).await;
    s.bucket.counts.lock().unwrap().deny_absent = true;
    s.run(0).await;
    assert_eq!(s.bucket.counts.lock().unwrap().conditional, 1);
    let cfg = r2::load_config(s.db.data_dir()).unwrap();
    r2::save_config(s.db.data_dir(), cfg).unwrap();
    s.bucket.counts.lock().unwrap().head_error = Some(StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(s.execute(s.job(1, "frame")).await["status"], "failed");
    {
        let mut c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.models), (2, 1, 1));
        c.head_error = None;
        c.bad_delivery = true;
    }
    assert_eq!(s.execute(s.job(2, "frame")).await["status"], "failed");
    {
        let mut c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.models), (3, 1, 1));
        c.bad_delivery = false;
    }
    s.run(3).await;
    {
        let c = s.bucket.counts.lock().unwrap();
        assert_eq!((c.heads, c.puts, c.models), (4, 1, 2));
    }
    s.finish().await;
}
