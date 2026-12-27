//! Loopback origin deliberately breaks HTTP bodies, not the submission API.
#[path = "support/fixtures.rs"]
mod samples;
#[allow(dead_code)]
mod support;
use axum::{Router, http::Method};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use support::request;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

#[derive(Default)]
struct Log {
    creates: Vec<String>,
    gets: Vec<(String, usize)>,
}
#[derive(Clone)]
struct Origin {
    base: String,
    log: Arc<Mutex<Log>>,
    held: Arc<AtomicBool>,
}
impl Origin {
    async fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = Self {
            base: format!("http://{}", listener.local_addr().unwrap()),
            log: Default::default(),
            held: Arc::new(AtomicBool::new(true)),
        };
        let source = site.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let one = source.clone();
                tokio::spawn(async move {
                    let _ = one.handle(stream).await;
                });
            }
        });
        site
    }
    async fn handle(&self, mut sock: TcpStream) -> std::io::Result<()> {
        let mut data = Vec::new();
        let (head, body) = loop {
            let mut buf = [0; 4096];
            let n = sock.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&data[..end]).to_lowercase();
                let len = header
                    .lines()
                    .find_map(|h| h.strip_prefix("content-length: ")?.parse::<usize>().ok())
                    .unwrap_or(0);
                if data.len() >= end + 4 + len {
                    break (header, &data[end + 4..end + 4 + len]);
                }
            }
        };
        let path = head.split_whitespace().nth(1).unwrap();
        if head.starts_with("post ") {
            let job: Value = serde_json::from_slice(body).unwrap();
            let name = job["prompt"].as_str().unwrap().to_owned();
            self.log.lock().unwrap().creates.push(name.clone());
            let json =
                json!({"status":"succeeded","video_url":format!("{}/artifact/{name}",self.base)})
                    .to_string();
            sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",json.len()).as_bytes()).await?;
            return Ok(());
        }
        let name = path.strip_prefix("/artifact/").unwrap();
        let offset = head
            .lines()
            .find_map(|s| {
                s.strip_prefix("range: bytes=")?
                    .strip_suffix('-')?
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0);
        if offset != 0 {
            assert!(head.contains("if-range: \"asset-v1\""));
        }
        self.log.lock().unwrap().gets.push((name.into(), offset));
        let mut raw = samples::mp4();
        match name {
            "truncated" => raw.truncate(raw.len() - 1),
            "header-only" => raw.truncate(28),
            "denied" => raw = b"<html>not the requested result</html>".to_vec(),
            _ => {}
        }
        let range = if offset > 0 {
            format!(
                "206 Partial Content\r\nContent-Range: bytes {offset}-{}/{}",
                raw.len() - 1,
                raw.len()
            )
        } else {
            "200 OK".to_owned()
        };
        sock.write_all(format!("HTTP/1.1 {range}\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nETag: \"asset-v1\"\r\nConnection: close\r\n\r\n",raw.len()-offset).as_bytes()).await?;
        if name == "resume" && offset < 300 {
            sock.write_all(&raw[offset..offset + 100]).await?;
            tokio::time::sleep(Duration::from_millis(15)).await;
            return Ok(());
        }
        if name.starts_with("hold") {
            sock.write_all(&raw[..50]).await?;
            while self.held.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            sock.write_all(&raw[50..]).await
        } else {
            sock.write_all(&raw[offset..]).await
        }
    }

    async fn submit(&self, app: &Router, name: &str) -> String {
        let body = json!({"type":"canvas_video","operation":"video","model":"fixture","prompt":name,
        "clientOperationId":Uuid::new_v4().to_string(),"input":{"mode":"video","config":{
            "model":"fixture","apiKey":"test","baseUrl":format!("{}/v1",self.base),"interfaceType":"async-video-generic"
        }}});
        let (code, doc) = request(app, Method::POST, "/api/tasks", "", Some(body)).await;
        assert_eq!(code, 200, "{doc}");
        doc["data"]["id"].as_str().unwrap().to_owned()
    }
}

async fn done(app: &Router, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let (_, reply) = request(app, Method::GET, &format!("/api/tasks/{id}"), "", None).await;
            let task = &reply["data"];
            if !matches!(task["status"].as_str(), Some("queued" | "running")) {
                return task.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("task never returned a final receipt")
}

async fn resources(app: &Router) -> Vec<Value> {
    let (status, reply) = request(app, Method::GET, "/api/resources", "", None).await;
    assert_eq!(status, 200);
    reply["data"].as_array().unwrap().clone()
}

#[tokio::test]
async fn receipt_write_failure_keeps_original_for_recovery_and_leaves_no_resource_or_preview() {
    use beeftv_db::{Database, DbConfig};
    let dir = std::env::temp_dir().join(format!("media-receipt-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let app = support::router_for_db(false, db.clone()).await;
    sqlx::query("CREATE TRIGGER reject_delivery BEFORE UPDATE OF result_json ON tasks
        WHEN NEW.error_code='DELIVERY_PENDING' AND json_array_length(NEW.result_json,'$.deliverySlots')>0
        BEGIN SELECT RAISE(ABORT,'fixture progress write failure'); END")
        .execute(db.pool()).await.unwrap();
    let origin = Origin::spawn().await;
    let id = origin.submit(&app, "transaction").await;
    let task = done(&app, &id).await;
    assert_eq!(task["errorCode"], "DELIVERY_PENDING", "{task}");
    let data: Value = serde_json::from_str(task["resultJson"].as_str().unwrap()).unwrap();
    assert_eq!(data["deliverySlots"], json!([]));
    assert!(resources(&app).await.is_empty());
    for entry in std::fs::read_dir(dir.join("resources")).unwrap() {
        assert_eq!(std::fs::read_dir(entry.unwrap().path()).unwrap().count(), 0);
    }
    assert!(!dir.join("thumbnails").exists());
    sqlx::query("DROP TRIGGER reject_delivery")
        .execute(db.pool())
        .await
        .unwrap();
    let (status, receipt) = request(
        &app,
        Method::POST,
        &format!("/api/tasks/{id}/recover"),
        "",
        None,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    let task = done(&app, &id).await;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(resources(&app).await.len(), 1);
    let log = origin.log.lock().unwrap();
    assert_eq!(log.creates, ["transaction"]);
    assert_eq!(log.gets.len(), 2);
}

#[tokio::test]
async fn video_transfer_resumes_the_same_ticket_and_cancellation_releases_a_download_slot() {
    let app = support::workspace(false).await;
    let origin = Origin::spawn().await;
    for name in ["header-only", "truncated", "denied"] {
        let id = origin.submit(&app, name).await;
        let task = done(&app, &id).await;
        assert_eq!(task["status"], "failed", "{task}");
        assert_eq!(task["errorCode"], "DELIVERY_PENDING");
    }
    assert!(resources(&app).await.is_empty());
    let id = origin.submit(&app, "resume").await;
    let task = done(&app, &id).await;
    assert_eq!(task["errorCode"], "DELIVERY_PENDING", "{task}");
    assert!(resources(&app).await.is_empty());
    let (status, receipt) = request(
        &app,
        Method::POST,
        &format!("/api/tasks/{id}/recover"),
        "",
        None,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(done(&app, &id).await["status"], "succeeded");
    let rows = resources(&app).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["size"], samples::mp4().len());
    assert_eq!(
        rows[0]["etag"],
        format!(
            "\"{}\"",
            beeftv_providers::cloud_sign::sha256_hex(&samples::mp4())
        )
    );
    {
        let log = origin.log.lock().unwrap();
        assert_eq!(log.creates.iter().filter(|s| *s == "resume").count(), 1);
        assert_eq!(
            log.gets
                .iter()
                .filter_map(|(id, n)| (id == "resume").then_some(*n))
                .collect::<Vec<_>>(),
            [0, 100, 200, 300]
        );
    }

    // This workspace has one generation slot. Two simultaneous blocked
    // downloads must leave room for the next model request, not a third GET.
    let mut tasks = vec![];
    for i in 0..3 {
        tasks.push(origin.submit(&app, &format!("hold-{i}")).await);
    }
    let downloads = || {
        origin
            .log
            .lock()
            .unwrap()
            .gets
            .iter()
            .filter(|(id, _)| id.starts_with("hold-"))
            .count()
    };
    let created = || origin.log.lock().unwrap().creates.len();
    tokio::time::timeout(Duration::from_secs(8), async {
        while created() < 7 || downloads() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(downloads(), 2);
    let (code, _) = request(
        &app,
        Method::POST,
        &format!("/api/tasks/{}/cancel", tasks[1]),
        "",
        None,
    )
    .await;
    assert_eq!(code, 200);
    tokio::time::timeout(Duration::from_secs(5), async {
        while downloads() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stopped task kept the transfer slot");
    origin.held.store(false, Ordering::Relaxed);
    for (index, id) in tasks.iter().enumerate() {
        let expected = if index == 1 { "cancelled" } else { "succeeded" };
        assert_eq!(done(&app, id).await["status"], expected);
    }
    assert_eq!(resources(&app).await.len(), 3);
}
