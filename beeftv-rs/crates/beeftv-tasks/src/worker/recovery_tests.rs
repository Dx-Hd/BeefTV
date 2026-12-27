use super::*;
use beeftv_db::{
    DbConfig,
    repo::{CreateTaskBindingInput, CreateTaskInput},
};
use std::sync::atomic::AtomicUsize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
    time::timeout,
};
use uuid::Uuid;

struct Workspace {
    db: Database,
    id: String,
    storage: LocalResourceStore,
}

impl Workspace {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-receipt-test-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig {
            data_dir: dir.clone(),
            dsn: Some("sqlite::memory:".into()),
        })
        .await
        .unwrap();
        db.ensure_core_tables().await.unwrap();
        let id = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        Self {
            db,
            id,
            storage: LocalResourceStore::from_data_dir(dir),
        }
    }

    fn start(&self) -> TaskWorkerHandle {
        spawn_task_worker(
            self.db.clone(),
            TextReplayHub::new(),
            self.storage.clone(),
            PluginRegistry::with_builtins(),
            1,
        )
    }

    async fn task(&self, kind: &str, config: Value) -> TaskRow {
        repo::create_task(
            self.db.pool(),
            &self.id,
            CreateTaskInput {
                project_id: String::new(),
                client_operation_id: None,
                task_type: format!("canvas_{kind}"),
                prompt: "scene".into(),
                operation: kind.into(),
                provider: String::new(),
                model: "unit-model".into(),
                input_json: json!({"mode":kind, "config": config}).to_string(),
            },
        )
        .await
        .unwrap()
    }

    async fn wait(&self, id: &str, ready: impl Fn(&TaskRow) -> bool) -> TaskRow {
        timeout(Duration::from_secs(10), async {
            loop {
                let row = repo::get_task(self.db.pool(), &self.id, id)
                    .await
                    .unwrap()
                    .unwrap();
                if ready(&row) {
                    return row;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("task did not reach the expected status")
    }

    async fn terminal(&self, task: &TaskRow) -> TaskRow {
        self.wait(&task.id, |row| {
            matches!(row.status.as_str(), "succeeded" | "failed" | "cancelled")
        })
        .await
    }

    async fn recover(&self, worker: &TaskWorkerHandle, task: &TaskRow) -> TaskRow {
        repo::requeue_task(self.db.pool(), &self.id, task, true)
            .await
            .unwrap();
        worker.notify();
        self.terminal(task).await
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.db.data_dir());
    }
}

#[derive(Default)]
struct Requests {
    submissions: AtomicUsize,
    polls: AtomicUsize,
    missing: AtomicUsize,
    first: AtomicUsize,
    saved_header: AtomicBool,
}

struct Upstream {
    base_url: String,
    calls: Arc<Requests>,
    handle: JoinHandle<()>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Upstream {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let base_url = format!("{root}/v1");
        let calls = Arc::new(Requests::default());
        let counter = calls.clone();
        let handle = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let mut buffer = [0; 4096];
                while raw.len() < 16384 {
                    let Ok(size) = socket.read(&mut buffer).await else { break };
                    if size == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..size]);
                    if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let length = String::from_utf8_lossy(&raw[..end]).lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
                        }).unwrap_or(0);
                        if raw.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&raw);
                let mut content_type = "application/json";
                let mut status = "200 OK";
                let mut fixture_color = None;
                let body = if request.starts_with("POST /v1/videos/generations ") {
                    counter.submissions.fetch_add(1, Ordering::SeqCst);
                    json!({"id":"receipt-9","status":"pending"}).to_string()
                } else if request.starts_with("GET /v1/videos/generations/receipt-9 ") {
                    counter.polls.fetch_add(1, Ordering::SeqCst);
                    json!({"status":"completed","video_url":format!("{root}/movie")}).to_string()
                } else if request.starts_with("GET /movie ") {
                    content_type = "video/mp4";
                    String::new()
                } else if request.starts_with("POST /v1/images/generations ") {
                    counter.submissions.fetch_add(1, Ordering::SeqCst);
                    let headers = request.to_ascii_lowercase();
                    counter.saved_header.store(
                        headers.contains("x-channel-marker: private-fixture")
                            && headers.contains("authorization: bearer test-value"),
                        Ordering::SeqCst,
                    );
                    json!({"data":[
                        {"url":format!("{root}/first")},
                        {"url":format!("{root}/second?marker=fixture-only")}
                    ]})
                    .to_string()
                } else if request.starts_with("POST /v1/chat/completions ") {
                    counter.submissions.fetch_add(1, Ordering::SeqCst);
                    json!({"choices":[]}).to_string()
                } else if request.starts_with("GET /first ") {
                    counter.first.fetch_add(1, Ordering::SeqCst);
                    content_type = "image/png";
                    fixture_color = Some(32);
                    String::new()
                } else if request.starts_with("GET /second?marker=fixture-only ") {
                    if counter.missing.fetch_add(1, Ordering::SeqCst) == 0 {
                        status = "503 Service Unavailable";
                        "missing".into()
                    } else {
                        content_type = "image/png";
                        fixture_color = Some(160);
                        String::new()
                    }
                } else {
                    status = "404 Not Found";
                    "not found".into()
                };
                let mut body = body.into_bytes();
                if content_type == "video/mp4" {
                    body = samples::mp4();
                }
                if let Some(color) = fixture_color {
                    image::GrayImage::from_pixel(2, 2, image::Luma([color]))
                        .write_to(&mut std::io::Cursor::new(&mut body), image::ImageFormat::Png)
                        .unwrap();
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        Self {
            base_url,
            calls,
            handle,
        }
    }
}

#[tokio::test]
async fn accepted_video_polls_the_original_receipt_after_restart_and_unknown_task_stays_blocked() {
    let server = Upstream::start().await;
    let ws = Workspace::new().await;
    let config = json!({"baseUrl": server.base_url});
    let video = ws.task("video", config.clone()).await;
    let worker = ws.start();
    let accepted = ws
        .wait(&video.id, |t| {
            !t.provider_request_id.is_empty() || t.status == "failed"
        })
        .await;
    assert_eq!(
        accepted.provider_request_id, "receipt-9",
        "{}",
        accepted.error
    );
    worker.shutdown();
    drop(
        timeout(
            Duration::from_secs(2),
            worker.permits.clone().acquire_owned(),
        )
        .await
        .unwrap()
        .unwrap(),
    );
    let unknown = ws.task("video", config).await;
    assert_eq!(
        repo::claim_next_queued_task(ws.db.pool())
            .await
            .unwrap()
            .unwrap()
            .id,
        unknown.id
    );

    let restarted = ws.start();
    let recovered = ws.terminal(&video).await;
    assert_eq!(recovered.status, "succeeded", "{}", recovered.error);
    assert_eq!(recovered.provider_request_id, "receipt-9");
    assert_eq!(recovered.attempts, 2);
    let blocked = ws.terminal(&unknown).await;
    assert_eq!(blocked.error_code, "SUBMISSION_UNKNOWN");
    assert!(
        repo::requeue_task(ws.db.pool(), &ws.id, &blocked, true)
            .await
            .is_err()
    );
    assert_eq!(server.calls.submissions.load(Ordering::SeqCst), 1);
    assert_eq!(server.calls.polls.load(Ordering::SeqCst), 1);
    restarted.shutdown();
}

#[tokio::test]
async fn partial_image_and_missing_node_recover_without_resubmission_or_duplicate_resources() {
    let server = Upstream::start().await;
    let ws = Workspace::new().await;
    beeftv_core::model_config::save(ws.db.data_dir(), json!({
        "channels":[{"id":"images","enabled":true,"baseUrl":server.base_url,
          "apiKey":"test-value","headers":[{"name":"x-channel-marker","value":"private-fixture"}]}]
    }), 1).unwrap();
    let image = ws.task("image", json!({
        "channelId":"images","baseUrl":server.base_url,"apiKey":"","secretKey":"","headers":[]
    })).await;
    let canvas = repo::create_canvas_project(
        ws.db.pool(),
        &ws.id,
        None,
        "shot".into(),
        json!({"nodes":[]}).to_string(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    repo::create_task_binding(
        ws.db.pool(),
        &ws.id,
        CreateTaskBindingInput {
            task_id: image.id.clone(),
            canvas_project_id: canvas.id.clone(),
            node_id: "target".into(),
            target_type: "canvas_node".into(),
            target_field: "result".into(),
        },
    )
    .await
    .unwrap();
    let worker = ws.start();
    let first = ws.terminal(&image).await;
    assert_eq!(first.error_code, "DELIVERY_PENDING", "{}", first.error);
    assert_ne!(first.status, "succeeded");
    assert!(server.calls.saved_header.load(Ordering::SeqCst));
    assert!(!first.result_json.contains("fixture-only"));
    let partial: Value = serde_json::from_str(&first.result_json).unwrap();
    assert_eq!(partial["deliverySlots"], json!([0]));
    let source_dir = ws.db.data_dir().join("pending-media");
    let entries = std::fs::read_dir(&source_dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    let enc = std::fs::read_to_string(entries[0].path()).unwrap();
    assert!(enc.starts_with("enc:v1:") && !enc.contains("fixture-only"));

    let binding = ws.recover(&worker, &first).await;
    assert_eq!(binding.error_code, "BINDING_PENDING", "{}", binding.error);
    assert_ne!(binding.status, "succeeded");
    assert_eq!(std::fs::read_dir(&source_dir).unwrap().count(), 0);
    repo::update_canvas_project(
        ws.db.pool(),
        &ws.id,
        &canvas.id,
        None,
        Some(
            json!({"nodes":[{"id":"target","type":"image","metadata":{"taskId":image.id}}]})
                .to_string(),
        ),
        Some(canvas.revision),
    )
    .await
    .unwrap()
    .unwrap();
    let completed = ws.recover(&worker, &binding).await;
    assert_eq!(completed.status, "succeeded", "{}", completed.error);
    assert!(completed.error_code.is_empty());
    let payload: Value = serde_json::from_str(&completed.result_json).unwrap();
    assert_eq!(payload["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(payload["outputs"][0], partial["outputs"][0]);
    let saved = repo::get_canvas_project(ws.db.pool(), &ws.id, &canvas.id)
        .await
        .unwrap()
        .unwrap();
    let canvas_doc: Value = serde_json::from_str(&saved.payload_json).unwrap();
    assert_eq!(
        canvas_doc["nodes"][0]["metadata"]["storageKey"],
        payload["images"][0]["storageKey"]
    );
    assert_eq!(
        repo::list_resources(ws.db.pool(), &ws.id, None, 50)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(server.calls.submissions.load(Ordering::SeqCst), 1);
    assert_eq!(server.calls.first.load(Ordering::SeqCst), 1);
    assert_eq!(server.calls.missing.load(Ordering::SeqCst), 2);
    worker.shutdown();
}

#[tokio::test]
async fn empty_provider_text_response_does_not_report_success() {
    let server = Upstream::start().await;
    let ws = Workspace::new().await;
    let task = ws.task("text", json!({"baseUrl":server.base_url})).await;
    let worker = ws.start();
    let row = ws.terminal(&task).await;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code, "NO_RESULT", "{}", row.error);
    assert!(row.result_json.is_empty());
    assert_eq!(server.calls.submissions.load(Ordering::SeqCst), 1);
    worker.shutdown();
}

#[tokio::test]
async fn account_peers_share_capacity_and_missing_channels_fail_without_fabricated_outputs() {
    let ws = Workspace::new().await;
    let other = Workspace::new().await;
    let owner = ws.start();
    let permit = owner.permits.clone().acquire_owned().await.unwrap();
    let tasks = [
        other.task("text", json!({})).await,
        other.task("video", json!({})).await,
        other.task("image", json!({})).await,
    ];
    let peer = owner.spawn_peer(
        other.db.clone(),
        TextReplayHub::new(),
        other.storage.clone(),
        PluginRegistry::with_builtins(),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        repo::get_task(other.db.pool(), &other.id, &tasks[0].id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "queued"
    );
    drop(permit);
    for task in tasks {
        let row = other.terminal(&task).await;
        assert_eq!(row.error_code, "PROVIDER_NOT_CONFIGURED", "{}", row.error);
        assert!(row.result_json.is_empty());
    }
    assert!(
        repo::list_resources(other.db.pool(), &other.id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    peer.shutdown();
    owner.shutdown();
}
