use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_core::password::sha256_hex;
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::{ffmpeg, probe, storage::LocalResourceStore};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

#[path = "resource_resume_api/cleanup.rs"]
mod cleanup;

const OWNER: &str = "media-owner";
const OTHER: &str = "media-other";
const KEY: &str = "k-31-upload-try";
const API: &str = "/api/resources";

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("beeftv-upload-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    async fn open(&self) -> Database {
        let db = Database::open(&DbConfig::from_data_dir(&self.0))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        db
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app(db: &Database, owner: &str) -> Router {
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
    worker.shutdown();
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.to_owned(), None));
    build_router(AppState {
        db: db.clone(),
        workspace_id: owner.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    })
}

async fn send(
    app: &Router,
    verb: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
    expected: u16,
) -> (HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(verb).uri(format!("{API}{path}"));
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    let res = app
        .clone()
        .oneshot(builder.body(body.into()).unwrap())
        .await
        .unwrap();
    let (head, body) = res.into_parts();
    let bytes = to_bytes(body, 10 << 20).await.unwrap();
    assert_eq!(
        head.status.as_u16(),
        expected,
        "{verb} {path} {}",
        String::from_utf8_lossy(&bytes[..bytes.len().min(400)])
    );
    (head.headers, bytes.to_vec())
}

async fn request(
    app: &Router,
    verb: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
    expected: u16,
) -> Value {
    let (_, bytes) = send(app, verb, path, headers, body, expected).await;
    let out: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(out["code"] == 0, expected == 200, "{out}");
    out["data"].clone()
}

async fn upload(
    app: &Router,
    path: &str,
    key: &str,
    data: &[u8],
    video: bool,
    expected: u16,
) -> Value {
    let (kind, filename, mime) = if video {
        ("video", "movie.mp4", "video/mp4")
    } else {
        ("file", "item.bin", "application/octet-stream")
    };
    let mut body=format!("--XYZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--XYZ\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n--XYZ\r\nContent-Disposition: form-data; name=\"width\"\r\n\r\n19\r\n--XYZ--\r\n").as_bytes());
    let mut headers = vec![("Content-Type", "multipart/form-data; boundary=XYZ")];
    if !key.is_empty() {
        headers.push(("X-Idempotency-Key", key));
    }
    request(app, "POST", path, &headers, body, expected).await["resource"].clone()
}

async fn control(app: &Router, method: &str, path: &str, expected: u16) -> Value {
    request(app, method, path, &[], Body::empty(), expected).await
}

#[tokio::test]
async fn ordinary_replay_checks_content_and_repairs_missing_local_bytes() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let foreign = app(&db, OTHER);
    let (first, replay) = tokio::join!(
        upload(&owner, "", KEY, b"same", false, 200),
        upload(&owner, "/upload", KEY, b"same", false, 200)
    );
    let id = first["id"].as_str().unwrap();
    assert_eq!(replay["id"], id);
    assert_eq!(first["width"], 19);
    upload(&owner, "", KEY, b"diff", false, 409).await;
    let row = repo::resource_by_upload_key(db.pool(), OWNER, &sha256_hex(KEY))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, id);
    let file = dir.0.join("resources").join(row.object_key);
    assert_eq!(fs::read(&file).unwrap(), b"same");
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    fs::remove_file(file).unwrap();
    let restored = upload(&owner, "", KEY, b"same", false, 200).await;
    assert_eq!(restored["id"], id);
    assert_eq!(
        send(
            &owner,
            "GET",
            &format!("/{id}/content"),
            &[],
            Body::empty(),
            200
        )
        .await
        .1,
        b"same"
    );
    assert_ne!(
        upload(&foreign, "", KEY, b"same", false, 200).await["id"],
        id
    );
    let no_key = upload(&owner, "", "", b"same", false, 200).await;
    assert_ne!(
        upload(&owner, "", "", b"same", false, 200).await["id"],
        no_key["id"]
    );
    assert_eq!(
        repo::list_resources(db.pool(), OWNER, None, 10)
            .await
            .unwrap()
            .len(),
        3
    );
    db.pool().close().await;
}

#[tokio::test]
async fn switching_backend_restarts_unknown_sessions_and_reuses_go_style_resource_keys() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let obsolete = "deadbeef1234567890abcdef";
    let abandoned = dir.0.join("chunk-sessions").join(obsolete);
    fs::create_dir_all(&abandoned).unwrap();
    fs::write(abandoned.join("chunk-0"), b"unfinished").unwrap();
    control(
        &owner,
        "POST",
        &format!("/uploads/{obsolete}/complete"),
        400,
    )
    .await;
    let spec = json!({"fileName":"document.bin","kind":"file","size":4,"width":19});
    let started = start(&owner, &spec, 200).await;
    let session = started["uploadId"].as_str().unwrap();
    assert_ne!(session, obsolete);
    assert_eq!(started["received"], json!([]));
    chunk(&owner, session, 0, b"test".to_vec(), 200).await;
    let result = control(&owner, "POST", &format!("/uploads/{session}/complete"), 200).await;
    assert_eq!(
        upload(&owner, "", KEY, b"test", false, 200).await["id"],
        result["resource"]["id"]
    );
    assert_eq!(fs::read(abandoned.join("chunk-0")).unwrap(), b"unfinished");
    control(
        &owner,
        "DELETE",
        &format!("/{}", result["resource"]["id"].as_str().unwrap()),
        200,
    )
    .await;

    // 旧后端只有 resources.upload_key，尚不存在 Rust 分片收据。
    let stored = LocalResourceStore::from_data_dir(db.data_dir())
        .put_bytes(
            OWNER,
            "legacy",
            Some("document.bin"),
            Some("text/plain"),
            b"test",
        )
        .await
        .unwrap();
    let previous = repo::create_resource_with_receipt(
        db.pool(),
        OWNER,
        repo::CreateResourceInput {
            id: Some("legacy".into()),
            kind: "file".into(),
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: "text/plain".into(),
            size: 4,
            width: 19,
            height: 0,
            duration_ms: 0,
            etag: String::new(),
        },
        "",
        "",
        Some(repo::UploadCommit {
            key: &sha256_hex(KEY),
            source: repo::UploadSource::Multipart,
            retry: None,
        }),
    )
    .await
    .unwrap();
    upload(&owner, "", KEY, b"diff", false, 409).await;
    assert_eq!(
        upload(&owner, "", KEY, b"test", false, 200).await["id"],
        previous.id
    );
    let mut wrong = spec.clone();
    wrong["width"] = json!(180);
    start(&owner, &wrong, 409).await;
    let ready = start(&owner, &spec, 200).await;
    assert_eq!(ready["received"], json!([0]));
    let receipt = control(
        &owner,
        "POST",
        &format!("/uploads/{}/complete", ready["uploadId"].as_str().unwrap()),
        200,
    )
    .await;
    assert_eq!(receipt["resource"]["id"], previous.id);
    assert_eq!(
        repo::list_resources(db.pool(), OWNER, None, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    db.pool().close().await;
}

async fn import(app: &Router, link: &str, code: u16) -> Value {
    let (_, body) = send(
        app,
        "POST",
        "/import",
        &[
            ("Content-Type", "application/json"),
            ("X-Idempotency-Key", KEY),
            ("Cookie", "fixture-no-forward=true"),
            ("Authorization", "Bearer fixture-never-forward"),
        ],
        json!({"url":link,"kind":"image"}).to_string(),
        code,
    )
    .await;
    let out: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(out["code"] == 0, code == 200);
    assert!(!out.to_string().contains("fake-presigned-value"));
    out["data"]["resource"].clone()
}

#[tokio::test]
async fn signed_import_retries_failures_and_replays_one_receipt_without_refetch() {
    use axum::{http::StatusCode, response::IntoResponse, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let foreign = app(&db, OTHER);
    let image_path = dir.0.join("small.png");
    image::RgbImage::from_fn(53, 39, |x, y| image::Rgb([(x * y) as u8, x as u8, y as u8]))
        .save(&image_path)
        .unwrap();
    let bytes = fs::read(image_path).unwrap();
    let reply = bytes.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let endpoint = Router::new()
        .route(
            "/image",
            get(move |headers: HeaderMap| {
                let reply = reply.clone();
                let seen = seen.clone();
                async move {
                    assert!(
                        !headers.contains_key("authorization") && !headers.contains_key("cookie")
                    );
                    if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                        return (StatusCode::BAD_GATEWAY, "fake-presigned-value").into_response();
                    }
                    ([("content-type", "application/octet-stream")], reply).into_response()
                }
            }),
        )
        .route(
            "/html",
            get(|| async { axum::response::Html("<h1>Login</h1>") }),
        )
        .route(
            "/blocked",
            get(|| async {
                axum::response::Redirect::temporary("http://169.254.169.254/restricted")
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, endpoint).await.unwrap() });
    import(&owner, "file:///fake-presigned-value", 400).await;
    import(&owner, &format!("{base}/blocked"), 400).await;
    import(&owner, &format!("{base}/html"), 400).await;
    let location = format!("{base}/image?token=fake-presigned-value");
    import(&owner, &location, 502).await;
    assert!(
        repo::list_resources(db.pool(), OWNER, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let (first, replay) = tokio::join!(
        import(&owner, &location, 200),
        import(&owner, &location, 200)
    );
    assert_eq!(first, replay);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(first["width"], 53);
    assert_eq!(first["height"], 39);
    assert_eq!(first["mimeType"], "image/png");
    let id = first["id"].as_str().unwrap();
    let path = format!("/{id}/file");
    assert_eq!(
        send(&owner, "GET", &path, &[], Body::empty(), 200).await.1,
        bytes
    );
    control(&foreign, "GET", &path, 404).await;
    let other = import(&foreign, &location, 200).await;
    assert_ne!(other["id"], id);
    task.abort();
    assert_eq!(import(&owner, &location, 200).await, first);
    import(&owner, &format!("{base}/other"), 409).await;
    let hash = repo::import_hash(db.pool(), OWNER, id)
        .await
        .unwrap()
        .unwrap();
    assert!(hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()));
    db.pool().close().await;
}

async fn start(app: &Router, spec: &Value, status: u16) -> Value {
    request(
        app,
        "POST",
        "/uploads",
        &[
            ("Content-Type", "application/json"),
            ("X-Idempotency-Key", KEY),
        ],
        spec.to_string(),
        status,
    )
    .await
}
async fn chunk(app: &Router, id: &str, index: u32, body: Vec<u8>, expected: u16) {
    request(
        app,
        "PUT",
        &format!("/uploads/{id}/chunks/{index}"),
        &[("Content-Type", "application/octet-stream")],
        body,
        expected,
    )
    .await;
}

#[tokio::test]
async fn interrupted_chunks_resume_verified_parts_and_atomically_replay_completion() {
    const CHUNK: usize = 8 << 20;
    let dir = Temp::new();
    let spec = json!({"fileName":"movie.bin","kind":"file","size":CHUNK+3,"width":19,"height":21,"durationMs":300,"idempotencyKey":KEY});
    let session = {
        let db = dir.open().await;
        let owner = app(&db, OWNER);
        let foreign = app(&db, OTHER);
        let started = start(&owner, &spec, 200).await;
        assert_eq!(started["received"], json!([]));
        assert_eq!(started["chunkCount"], 2);
        assert_eq!(started["chunkSize"], CHUNK);
        let id = started["uploadId"].as_str().unwrap();
        let mut bad = spec.clone();
        bad["width"] = json!(33);
        start(&owner, &bad, 409).await;
        bad["idempotencyKey"] = json!("changed");
        start(&owner, &bad, 400).await;
        chunk(&foreign, id, 1, vec![1, 2, 3], 404).await;
        chunk(&owner, id, 2, vec![1, 2, 3], 400).await;
        chunk(&owner, id, 1, vec![1, 2], 400).await;
        chunk(&owner, id, 1, vec![1, 2, 3], 200).await;
        chunk(&owner, id, 1, vec![1, 2, 3], 200).await;
        chunk(&owner, id, 1, vec![3, 4, 5], 409).await;
        control(&owner, "POST", &format!("/uploads/{id}/complete"), 400).await;
        assert!(
            repo::list_resources(db.pool(), OWNER, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        db.pool().close().await;
        id.to_owned()
    };
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let foreign = app(&db, OTHER);
    let pending = start(&owner, &spec, 200).await;
    assert_eq!(pending["uploadId"], session);
    assert_eq!(pending["received"], json!([1]));
    let parts = dir.0.join("resources/.uploads").join(&session);
    fs::write(parts.join("chunk-1.part"), [0, 0, 0]).unwrap();
    assert_eq!(start(&owner, &spec, 200).await["received"], json!([]));
    chunk(&owner, &session, 1, vec![1, 2, 3], 200).await;
    chunk(&owner, &session, 0, vec![7; CHUNK], 200).await;
    let finish = format!("/uploads/{session}/complete");
    control(&foreign, "POST", &finish, 404).await;
    let (first, replay) = tokio::join!(
        control(&owner, "POST", &finish, 200),
        control(&owner, "POST", &finish, 200)
    );
    assert_eq!(first, replay);
    let id = first["resource"]["id"].as_str().unwrap();
    assert_eq!(first["resource"]["durationMs"], 300);
    assert_eq!(
        repo::list_resources(db.pool(), OWNER, None, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(start(&owner, &spec, 200).await["received"], json!([0, 1]));
    assert!(!parts.exists());
    let file = send(
        &owner,
        "GET",
        &format!("/{id}/file"),
        &[],
        Body::empty(),
        200,
    )
    .await
    .1;
    assert!(file[..CHUNK].iter().all(|&v| v == 7));
    assert_eq!(file[CHUNK..], [1, 2, 3]);
    db.pool().close().await;
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    assert_eq!(control(&owner, "POST", &finish, 200).await, first);
    control(&owner, "DELETE", &format!("/{id}"), 200).await;
    assert_ne!(start(&owner, &spec, 200).await["uploadId"], session);
    db.pool().close().await;
}

#[tokio::test]
async fn cache_rejects_an_unsafe_database_key_and_preserves_source() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let saved = upload(&owner, "", KEY, b"synthetic video", true, 200).await;
    let id = saved["id"].as_str().unwrap();
    let row = repo::get_resource(db.pool(), OWNER, id)
        .await
        .unwrap()
        .unwrap();
    let fake_key = format!("../resources/{}", row.object_key);
    repo::update_playback(db.pool(), &row, "ready", &fake_key, "")
        .await
        .unwrap();
    control(&owner, "DELETE", "/playback-cache", 409).await;
    control(&owner, "GET", &format!("/{id}/file?variant=playback"), 409).await;
    assert_eq!(
        fs::read(dir.0.join("resources").join(row.object_key)).unwrap(),
        b"synthetic video"
    );
    db.pool().close().await;
}

fn movie(dir: &Path) -> PathBuf {
    let still = dir.join("frame.png");
    image::RgbImage::from_pixel(64, 64, image::Rgb([20, 30, 40]))
        .save(&still)
        .unwrap();
    let movie = dir.join("hevc.mp4");
    let mut cmd = std::process::Command::new(ffmpeg::resolve_ffmpeg().unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-loop",
            "1",
            "-framerate",
            "10",
            "-i",
        ])
        .arg(still)
        .args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=mono",
            "-t",
            "0.5",
            "-c:v",
            "libx265",
            "-x265-params",
            "pools=none:frame-threads=1:log-level=error",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-threads",
            "1",
            "-filter_threads",
            "1",
        ])
        .arg(&movie)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    movie
}

async fn settled(app: &Router, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let data = control(app, "GET", &format!("/{id}"), 200).await;
            if data["resource"]["playbackStatus"] != "processing" {
                return data["resource"].clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("等待 FFmpeg 超时")
}

#[tokio::test]
#[ignore = "needs FFmpeg and FFprobe with libx265, libx264 and AAC"]
async fn real_hevc_copy_supports_range_recovery_and_owner_only_clear() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let foreign = app(&db, OTHER);
    let movie = movie(&dir.0);
    assert_eq!(
        probe::probe_video(&movie).await.unwrap().video_codec,
        "hevc"
    );
    let bytes = fs::read(movie).unwrap();
    let source = upload(&owner, "", KEY, &bytes, true, 200).await;
    assert_eq!(source["playbackStatus"], "processing", "{source}");
    let id = source["id"].as_str().unwrap();
    let ready = settled(&owner, id).await;
    assert_eq!(ready["playbackStatus"], "ready", "{ready}");
    let compatible = dir.0.join("playback").join(format!("{id}.mp4"));
    let info = probe::probe_video(&compatible).await.unwrap();
    assert_eq!(info.video_codec, "h264");
    assert!(info.has_audio);
    let copy = fs::read(&compatible).unwrap();
    assert_ne!(copy, bytes);
    let raw_path = format!("/{id}/file");
    let variant = format!("{raw_path}?variant=playback&proxy=1");
    let forced = format!("/{id}/playback");
    let (raw_header, raw) = send(&owner, "GET", &raw_path, &[], Body::empty(), 200).await;
    assert_eq!(raw, bytes);
    let (cached_header, cached) = send(&owner, "GET", &variant, &[], Body::empty(), 200).await;
    assert_eq!(cached, copy);
    assert_ne!(cached_header["etag"], raw_header["etag"]);
    let (_, slice) = send(
        &owner,
        "GET",
        &variant,
        &[("Range", "bytes=4-10")],
        Body::empty(),
        206,
    )
    .await;
    assert_eq!(slice, copy[4..11]);
    let (_, all) = send(
        &owner,
        "GET",
        &variant,
        &[
            ("Range", "bytes=4-10"),
            ("If-Range", raw_header["etag"].to_str().unwrap()),
        ],
        Body::empty(),
        200,
    )
    .await;
    assert_eq!(all, copy);
    send(
        &owner,
        "GET",
        &variant,
        &[("If-None-Match", cached_header["etag"].to_str().unwrap())],
        Body::empty(),
        304,
    )
    .await;
    control(&foreign, "POST", &forced, 404).await;
    assert_eq!(
        control(&foreign, "DELETE", "/playback-cache", 200).await["cleared"],
        0
    );
    assert_eq!(
        control(&owner, "POST", &forced, 200).await["resource"]["playbackStatus"],
        "ready"
    );
    fs::remove_file(&compatible).unwrap();
    let (a, b) = tokio::join!(
        control(&owner, "POST", &forced, 200),
        control(&owner, "POST", &forced, 200)
    );
    for reply in [a, b] {
        assert!(matches!(
            reply["resource"]["playbackStatus"].as_str(),
            Some("processing" | "ready")
        ));
    }
    assert_eq!(settled(&owner, id).await["playbackStatus"], "ready");
    assert_eq!(
        control(&owner, "DELETE", "/playback-cache", 200).await["cleared"],
        1
    );
    assert!(!compatible.exists());
    let row = repo::get_resource(db.pool(), OWNER, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.playback_status, "none");
    assert_eq!(
        send(&owner, "GET", &variant, &[], Body::empty(), 200)
            .await
            .1,
        bytes
    );
    repo::update_playback(db.pool(), &row, "processing", "", "")
        .await
        .unwrap();
    assert_eq!(settled(&owner, id).await["playbackStatus"], "ready");
    assert_eq!(
        fs::read(dir.0.join("resources").join(row.object_key)).unwrap(),
        bytes
    );
    control(&owner, "DELETE", &format!("/{id}"), 200).await;
    assert!(!compatible.exists());

    let bad = upload(&owner, "", "bad", b"broken", true, 200).await;
    let bad_id = bad["id"].as_str().unwrap();
    control(&owner, "POST", &format!("/{bad_id}/playback"), 200).await;
    let failed = settled(&owner, bad_id).await;
    assert_eq!(failed["playbackStatus"], "failed");
    assert!(!failed["playbackError"].as_str().unwrap().is_empty());
    assert_eq!(
        control(&owner, "DELETE", "/playback-cache", 200).await["cleared"],
        1
    );
    assert_eq!(
        send(
            &owner,
            "GET",
            &format!("/{bad_id}/file"),
            &[],
            Body::empty(),
            200
        )
        .await
        .1,
        b"broken"
    );
    db.pool().close().await;
}
