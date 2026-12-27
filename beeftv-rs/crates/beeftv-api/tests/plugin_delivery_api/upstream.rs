use super::*;
#[path = "../support/fixtures.rs"]
mod samples;
use std::{
    io::Cursor,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

#[derive(Clone)]
pub struct Hit {
    pub cdn: bool,
    pub authorized: bool,
    pub custom: bool,
    pub range: String,
    pub validator: String,
}
#[derive(Default)]
struct Log {
    posts: Vec<Value>,
    gets: Vec<Hit>,
}
pub struct Server {
    pub origin: String,
    pub png: Arc<Vec<u8>>,
    log: Arc<Mutex<Log>>,
    ready: Arc<AtomicBool>,
    servers: Vec<JoinHandle<()>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        for handle in &self.servers {
            handle.abort();
        }
    }
}

#[derive(Clone)]
struct Fixture {
    api: String,
    cdn: String,
    png: Arc<Vec<u8>>,
    log: Arc<Mutex<Log>>,
    ready: Arc<AtomicBool>,
}
impl Server {
    pub async fn start() -> Self {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", app.local_addr().unwrap());
        let cdn = format!("http://{}", other.local_addr().unwrap());
        let mut png = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(11, 13, image::Rgb([23, 17, 89]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = Arc::new(png.into_inner());
        let log = Arc::<Mutex<Log>>::default();
        let ready = Arc::<AtomicBool>::default();
        let fixture = Fixture {
            api: origin.clone(),
            cdn,
            png: png.clone(),
            log: log.clone(),
            ready: ready.clone(),
        };
        let servers = vec![
            tokio::spawn(fixture.clone().listen(app, false)),
            tokio::spawn(fixture.listen(other, true)),
        ];
        Self {
            origin,
            png,
            log,
            ready,
            servers,
        }
    }
    pub fn release(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }
    pub fn latest(&self) -> Value {
        self.log.lock().unwrap().posts.last().unwrap().clone()
    }
    pub fn count(&self) -> usize {
        self.log.lock().unwrap().posts.len()
    }
    pub fn gets(&self) -> Vec<Hit> {
        self.log.lock().unwrap().gets.clone()
    }
}

impl Fixture {
    async fn listen(self, tcp: TcpListener, is_cdn: bool) {
        while let Ok((mut stream, _)) = tcp.accept().await {
            let mut input = Vec::new();
            let mut buffer = [0; 2048];
            while input.len() < 32 * 1024 {
                let Ok(size) = stream.read(&mut buffer).await else {
                    break;
                };
                if size == 0 {
                    break;
                }
                input.extend_from_slice(&buffer[..size]);
                let Some(end) = input.windows(4).position(|v| v == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&input[..end]).to_string();
                let value = |key: &str| {
                    head.lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case(key).then(|| v.trim().to_string())
                        })
                        .unwrap_or_default()
                };
                let len = value("content-length").parse::<usize>().unwrap_or_default();
                if input.len() < end + 4 + len {
                    continue;
                }
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .split('?')
                    .next()
                    .unwrap();
                if head.starts_with("POST ") {
                    let doc: Value =
                        serde_json::from_slice(&input[end + 4..end + 4 + len]).unwrap();
                    self.log.lock().unwrap().posts.push(doc.clone());
                    self.post(&mut stream, path, &doc).await;
                } else {
                    let auth = value("authorization");
                    let custom = value("x-channel-proof");
                    let hit = Hit {
                        cdn: is_cdn,
                        authorized: !auth.is_empty(),
                        custom: !custom.is_empty(),
                        range: value("range"),
                        validator: value("if-range"),
                    };
                    self.log.lock().unwrap().gets.push(hit.clone());
                    if !is_cdn
                        && (auth != "Bearer synthetic-delivery-key"
                            || custom != "test-private-marker")
                    {
                        reply(&mut stream, 401, "application/json", b"{}", "").await;
                    } else {
                        self.get(&mut stream, path, &hit).await;
                    }
                }
                break;
            }
        }
    }
    async fn post(&self, stream: &mut TcpStream, path: &str, body: &Value) {
        if path == "/v1/audio/speech" {
            reply(stream, 200, "audio/mpeg", &samples::mp3(), "").await;
            return;
        }
        let model = body["model"].as_str().unwrap();
        let (status, response) = match model {
            "moderation" => (
                400,
                json!({"error":{"code":"content_policy_violation","message":"private-error-data"}}),
            ),
            "denied" => (403, json!({"error":{"message":"private-error-data"}})),
            "gateway" => (503, json!({"message":"private-error-data"})),
            "disconnected" => return,
            "redirect-post" => {
                reply(
                    stream,
                    307,
                    "application/json",
                    b"{}",
                    "Location: /sensitive-create\r\n",
                )
                .await;
                return;
            }
            _ => {
                let origin = if model == "other" {
                    &self.cdn
                } else {
                    &self.api
                };
                (
                    200,
                    json!({"data":[{"url":format!("{origin}/asset/{model}?sig=private-result-param")}]}),
                )
            }
        };
        reply(
            stream,
            status,
            "application/json",
            response.to_string().as_bytes(),
            "X-Request-ID: fixture-response-27\r\n",
        )
        .await;
    }
    async fn get(&self, stream: &mut TcpStream, path: &str, hit: &Hit) {
        let ready = self.ready.load(Ordering::SeqCst);
        match path {
            "/asset/redirect" => {
                reply(
                    stream,
                    302,
                    "application/json",
                    b"",
                    &format!("Location: {}/image\r\n", self.cdn),
                )
                .await
            }
            "/asset/html" if !ready => {
                reply(
                    stream,
                    200,
                    "image/png",
                    b"<html>private-error-data</html>",
                    "",
                )
                .await
            }
            "/asset/resume" | "/asset/changed" => {
                let first = self.log.lock().unwrap().gets.len()
                    == if path.ends_with("resume") { 1 } else { 3 };
                if first {
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nETag: \"image-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        self.png.len()
                    );
                    stream.write_all(headers.as_bytes()).await.unwrap();
                    stream.write_all(&self.png[..32]).await.unwrap();
                    stream.flush().await.unwrap();
                    tokio::time::sleep(Duration::from_millis(60)).await;
                } else if !ready {
                    reply(stream, 503, "application/json", b"{}", "").await;
                } else if hit.range.is_empty() {
                    reply(
                        stream,
                        200,
                        "image/png",
                        &self.png,
                        "ETag: \"image-v2\"\r\n",
                    )
                    .await;
                } else {
                    let tag = if path.ends_with("changed") {
                        "image-v2"
                    } else {
                        "image-v1"
                    };
                    let extra = format!(
                        "ETag: \"{tag}\"\r\nContent-Range: bytes 32-{}/{}\r\n",
                        self.png.len() - 1,
                        self.png.len()
                    );
                    reply(stream, 206, "image/png", &self.png[32..], &extra).await;
                }
            }
            _ => reply(stream, 200, "image/png", &self.png, "").await,
        }
    }
}
async fn reply(stream: &mut TcpStream, status: u16, mime: &str, bytes: &[u8], extra: &str) {
    let headers = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
        bytes.len()
    );
    let _ = stream.write_all(headers.as_bytes()).await;
    let _ = stream.write_all(bytes).await;
}
