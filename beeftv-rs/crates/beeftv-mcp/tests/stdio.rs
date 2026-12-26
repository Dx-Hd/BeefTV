//! Real stdio process and loopback HTTP. No backend, user credentials or external services.
use axum::{
    Json, Router,
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use beeftv_db::{Database, DbConfig, repo};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
};

const SECRET: &str = "private-mcp-test-token";
const CLIENT: &str = "registered-mcp";
const APP: &str = env!("CARGO_BIN_EXE_beeftv-mcp");

#[derive(Default)]
struct Server {
    requests: Mutex<Vec<Value>>,
    revoked: AtomicBool,
    readonly: AtomicBool,
    bad_catalog: AtomicBool,
}

fn business() -> Value {
    let mut tools = Vec::new();
    for (name, method, path, readonly) in [
        ("business_get_project", "GET", "/projects/:id", true),
        ("business_projects_search", "GET", "/projects/search", true),
        ("business_tasks", "POST", "/tasks", false),
        ("upload", "POST", "/resources", false),
        ("chunk", "PUT", "/resources/uploads/:id/chunks/:index", false),
        ("binary", "GET", "/resources/:id/content", true),
        ("redirect", "GET", "/projects/redirect", true),
        ("bad_reply", "GET", "/projects/bad", true),
    ] {
        tools.push(json!({"id":name,"method":method,"path":path,"readOnly":readonly,
            "summary":format!("{method} {path}"),"submitsGeneration":name=="business_tasks",
            "params":{"type":"object","properties":{},"additionalProperties":false}}));
    }
    json!({"tools":tools,"readOnly":false})
}

fn ops(readonly: bool) -> Value {
    let mut ops = Vec::new();
    for (name, ro) in [
        ("canvas.get", true),
        ("canvas.create", false),
        ("canvas.external.write.undo", false),
        ("conversation.get", true),
        ("skill.publish.submit", false),
        ("skill.script.run", false),
        ("media.inspect", true),
        ("media.test", true),
    ] {
        ops.push(json!({"id":name,"readOnly":ro,"summary":"工作区工具","params":{"type":"object"}}))
    }
    json!({"ops":ops,"readOnly":readonly})
}

fn reply(v: Value) -> Response {
    Json(json!({"code":0,"data":v,"msg":"ok"})).into_response()
}

async fn serve(State(s): State<Arc<Server>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path();
    assert_eq!(parts.headers["x-beeftv-client"], CLIENT);
    assert_eq!(parts.headers["authorization"], format!("Bearer {SECRET}"));
    for header in ["x-beeftv-owner", "x-beeftv-session", "x-desktop-token", "cookie"] {
        assert!(!parts.headers.contains_key(header))
    }
    if s.revoked.load(Ordering::Relaxed) {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({"reason":"revoked","msg":SECRET})),
        )
            .into_response();
    }
    if path == "/prefix/api/ops" {
        return reply(ops(s.readonly.load(Ordering::Relaxed)));
    }
    if path == "/prefix/api/business/tools" {
        let mut catalog = business();
        if s.bad_catalog.load(Ordering::Relaxed) {
            catalog["tools"][0]["path"] = json!("/projects/../../ops/clients");
        }
        return reply(catalog);
    }
    let key = parts
        .headers
        .get("x-idempotency-key")
        .and_then(|v| v.to_str().ok());
    let mime = parts.headers.get("content-type").and_then(|v| v.to_str().ok());
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let data: Value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
    let row = json!({"method":parts.method.as_str(),"uri":parts.uri.to_string(),"key":key,"mime":mime,"data":data});
    s.requests.lock().unwrap().push(row.clone());
    match path {
        "/prefix/api/projects/redirect" => {
            axum::response::Redirect::temporary("/prefix/api/danger").into_response()
        }
        "/prefix/api/projects/bad" => {
            Json(json!({"code":409,"reason":"idempotency_conflict","data":SECRET,
            "msg":format!("untrusted text {SECRET}"),"details":{"path":"private-local-directory"}}))
            .into_response()
        }
        "/prefix/api/ops/media.inspect" => reply(json!({"op":"media.inspect","result":{"content":[
            {"type":"image","mimeType":"image/png","data":"aW1hZ2U=","sha256":"hash"},
            {"type":"audio","mimeType":"audio/wav","data":"YXVkaW8="},
            {"type":"media","mimeType":"video/mp4","data":"dmlkZW8="}
        ]}})),
        "/prefix/api/ops/media.test" => reply(json!({"apiKey":"must-remove","message":SECRET,
            "cookie":"private-cookie","filePath":"private-local-directory","env":{"SECRET":"private-variable"}})),
        "/prefix/api/resources/pic/content" => {
            ([("content-type", "image/png")], b"image".to_vec()).into_response()
        }
        _ => reply(row),
    }
}

struct Mock {
    server: Arc<Server>,
    url: String,
    handle: tokio::task::JoinHandle<()>,
}
impl Mock {
    async fn new() -> Self {
        let server = Arc::new(Server::default());
        let api = Router::new().fallback(serve).with_state(server.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/prefix/api", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        Self { server, url, handle }
    }
    fn records(&self) -> Vec<Value> {
        self.server.requests.lock().unwrap().clone()
    }
    fn mcp(&self, extras: &[&str]) -> Mcp {
        let mut args = vec!["--api-base", &self.url, "--client-id", CLIENT];
        args.extend_from_slice(extras);
        Mcp::spawn(&args)
    }
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct Mcp {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    id: i64,
}

impl Mcp {
    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(APP)
            .args(args)
            .env("BEEFTV_CLIENT_TOKEN", SECRET)
            .env("BEEFTV_OWNER_TOKEN", "unused")
            .env("CANVAS_BACKEND_DATA_DIR", "never-use-a-fallback")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self { child, lines, id: 0 }
    }
    async fn line(&mut self, frame: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(frame.as_bytes()).await.unwrap();
        stdin.write_all(b"\n").await.unwrap();
        stdin.flush().await.unwrap();
    }
    async fn response(&mut self) -> Value {
        let raw = tokio::time::timeout(Duration::from_secs(12), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        for value in [
            SECRET,
            "private-cookie",
            "private-variable",
            "private-local-directory",
            "must-remove",
        ] {
            assert!(!raw.contains(value));
        }
        serde_json::from_str(&raw).unwrap()
    }
    async fn send(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.line(&json!({"id":self.id,"method":method,"params":params,"jsonrpc":"2.0"}).to_string())
            .await;
        let reply = self.response().await;
        assert_eq!(reply["id"], self.id);
        assert_eq!(reply["jsonrpc"], "2.0");
        reply
    }
    async fn list(&mut self) -> Value {
        self.send("tools/list", json!({})).await["result"]["tools"].clone()
    }
    async fn tool(&mut self, name: &str, args: Value) -> Value {
        let reply = self
            .send("tools/call", json!({"name":name,"arguments":args}))
            .await;
        assert!(reply["result"]["content"].is_array(), "{reply}");
        reply["result"].clone()
    }
    async fn ok(&mut self, name: &str, args: Value) -> Value {
        let result = self.tool(name, args).await;
        assert_ne!(result["isError"], true, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    async fn reject(&mut self, name: &str, args: Value) -> Value {
        let result = self.tool(name, args).await;
        assert_eq!(result["isError"], true, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    async fn finish(mut self) {
        drop(self.child.stdin.take());
        let out = tokio::time::timeout(Duration::from_secs(8), self.child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
    }
}

fn has(tools: &Value, name: &str) -> bool {
    tools.as_array().unwrap().iter().any(|t| t["name"] == name)
}

#[tokio::test]
async fn stdio_discovers_authorized_tools_forwards_original_writes_and_honors_revocation() {
    let server = Mock::new().await;
    let mut m = server.mcp(&[]);
    m.line("{bad json").await;
    assert_eq!(m.response().await["error"]["code"], -32700);
    m.line(r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#)
        .await;
    assert!(m.response().await["error"].is_object());
    assert_eq!(
        m.send("initialize", json!({"protocolVersion":"2025-06-18"}))
            .await["result"]["protocolVersion"],
        "2025-06-18"
    );
    m.line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .await;
    m.line(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"canvas.create","arguments":{"operationId":"forbidden"}}}"#).await;
    let tools = m.list().await;
    for name in [
        "business.list",
        "business.call",
        "canvas.get",
        "canvas.create",
        "canvas.external.write.undo",
    ] {
        assert!(has(&tools, name))
    }
    for name in [
        "list_canvases",
        "conversation.get",
        "skill.publish.submit",
        "skill.script.run",
        "business_tasks",
    ] {
        assert!(!has(&tools, name))
    }
    assert_eq!(
        m.reject("canvas.create", json!({})).await["reason"],
        "missing_operation_id"
    );
    m.reject("canvas.create", json!({"operationId":"first","opId":"other"}))
        .await;
    assert!(server.records().is_empty());
    let op = json!({"operationId":"original-1","canvasId":"x"});
    for _ in 0..2 {
        let row = m.ok("canvas.create", op.clone()).await;
        assert_eq!(
            row["data"],
            json!({"opId":"original-1","params":{"canvasId":"x"}})
        );
        assert_eq!(row["uri"], "/prefix/api/ops/canvas.create");
    }
    let undo = m
        .ok(
            "canvas.external.write.undo",
            json!({"operationId":"undo-original","writeOpId":"original-1"}),
        )
        .await;
    assert_eq!(undo["data"]["params"]["writeOpId"], "original-1");
    assert_eq!(undo["data"]["opId"], "undo-original");
    server.server.readonly.store(true, Ordering::Relaxed);
    assert!(!has(&m.list().await, "canvas.create"));
    m.reject("canvas.create", op).await;
    m.reject(
        "business.call",
        json!({"tool":"business_tasks","operationId":"op-number1"}),
    )
    .await;
    server.server.revoked.store(true, Ordering::Relaxed);
    let denied = m.reject("canvas.get", json!({})).await;
    assert_eq!(denied["code"], 401);
    assert_eq!(denied["reason"], "revoked");
    assert!(m.send("tools/list", json!({})).await["error"].is_object());
    assert_eq!(server.records().len(), 3);
    m.finish().await;
}

#[tokio::test]
async fn business_gateway_constrains_paths_queries_and_paid_task_identity() {
    let server = Mock::new().await;
    let mut m = server.mcp(&[]);
    let list = m
        .ok("business.list", json!({"query":"project","readOnly":true}))
        .await;
    assert_eq!(list["count"], 4);
    let mut call =
        json!({"tool":"business_get_project","path":{"id":"场景 1"},"query":{"keyword":"a&b#c"}});
    let value = m.ok("business.call", call.clone()).await;
    assert_eq!(
        value["uri"],
        "/prefix/api/projects/%E5%9C%BA%E6%99%AF%201?keyword=a%26b%23c"
    );
    for danger in [
        ".",
        "..",
        "a/b",
        "%2e%2e",
        "//other.invalid",
        "search",
        "a?x",
        "a\\b",
        "x#y",
    ] {
        call["path"]["id"] = json!(danger);
        m.reject("business.call", call.clone()).await;
    }
    for invalid in [
        json!({"tool":"business_get_project"}),
        json!({"tool":"not-a-tool"}),
        json!({"tool":"business_get_project","path":{"id":"x","extra":"unsafe"}}),
        json!({"tool":"business_get_project","path":{"id":"x"},"headers":{"X-Desktop-Token":"bad"}}),
        json!({"tool":"upload","filePath":"arbitrary","operationId":"upload-123"}),
    ] {
        m.reject("business.call", invalid).await;
    }
    let task =
        json!({"tool":"business_tasks","operationId":"paid-call-1","body":{"input":{"prompt":"对象"}}});
    let row = m.ok("business.call", task.clone()).await;
    assert_eq!(row["uri"], "/prefix/api/tasks");
    assert_eq!(row["method"], "POST");
    assert_eq!(row["key"], "paid-call-1");
    assert_eq!(row["data"]["clientOperationId"], row["key"]);
    assert_eq!(row["data"]["input"]["metadata"]["clientOperationId"], row["key"]);
    for body in [
        json!({"clientOperationId":"other-id"}),
        json!({"input":{"metadata":{"clientOperationId":"other-id"}}}),
        json!({"input":false}),
    ] {
        let mut arg = task.clone();
        arg["body"] = body;
        m.reject("business.call", arg).await;
    }
    assert_eq!(
        m.reject("business.call", json!({"tool":"bad_reply"})).await["reason"],
        "idempotency_conflict"
    );
    assert_eq!(
        m.reject("business.call", json!({"tool":"redirect"})).await["reason"],
        "redirect_blocked"
    );
    assert_eq!(server.records().len(), 4);
    server.server.bad_catalog.store(true, Ordering::Relaxed);
    assert!(m.send("tools/list", json!({})).await["error"].is_object());
    m.reject("business.call", task).await;
    assert_eq!(server.records().len(), 4);
    m.finish().await;
}

#[tokio::test]
async fn attachments_use_inline_bytes_and_return_separate_mcp_media_blocks() {
    let server = Mock::new().await;
    let mut m = server.mcp(&["--all-business-tools"]);
    let tools = m.list().await;
    assert!(has(&tools, "upload"));
    assert!(!has(&tools, "business.call"));
    let upload = json!({"operationId":"upload-id","file":{"name":"fixture.png","mimeType":"image/png","data":"aW1hZ2U="}});
    let data = m.ok("upload", upload.clone()).await;
    assert!(data["mime"].as_str().unwrap().starts_with("multipart/form-data"));
    assert!(data["data"].as_str().unwrap().contains("fixture.png"));
    assert!(data["data"].as_str().unwrap().contains("image/png"));
    let mut chunk = upload;
    chunk["path"] = json!({"id":"chunked","index":"2"});
    let data = m.ok("chunk", chunk).await;
    assert_eq!(data["mime"], "application/octet-stream");
    assert_eq!(data["data"], "image");
    let file = m.tool("binary", json!({"path":{"id":"pic"}})).await;
    assert_eq!(
        file["content"][1],
        json!({"type":"image","mimeType":"image/png","data":"aW1hZ2U="})
    );
    let media = m.tool("media.inspect", json!({})).await;
    assert_eq!(media["content"][1]["type"], "image");
    assert_eq!(media["content"][2]["type"], "audio");
    let facts = &media["content"][0]["text"].as_str().unwrap();
    assert!(facts.contains("sha256") && !facts.contains("aW1hZ2U=") && !facts.contains("dmlkZW8="));
    assert_eq!(
        m.ok("media.test", json!({})).await,
        json!({"message":"[redacted]"})
    );
    m.finish().await;
    let mut m = server.mcp(&["--read-only"]);
    let tools = m.list().await;
    assert!(!has(&tools, "canvas.create") && has(&tools, "business.call"));
    let list = m.ok("business.list", json!({})).await;
    assert!(!has_by_id(&list["tools"], "upload"));
    m.reject(
        "business.call",
        json!({"tool":"upload","operationId":"upload-007"}),
    )
    .await;
    m.finish().await;
}

fn has_by_id(tools: &Value, id: &str) -> bool {
    tools.as_array().unwrap().iter().any(|row| row["id"] == id)
}

fn temp(name: &str) -> PathBuf {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("mcp {name} % # {suffix}"))
}

#[tokio::test]
async fn explicit_local_mode_reads_existing_wal_without_touching_the_database() {
    let dir = temp("只读");
    let cfg = DbConfig::from_data_dir(dir.clone());
    let db = Database::open(&cfg).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap();
    repo::create_canvas_project(db.pool(),&workspace.id,Some("doc".into()),"只读画布".into(),
        json!({"nodes":[{"id":"origin","type":"image","metadata":{"apiKey":"must-remove","filePath":"private-local-directory"}}],"connections":[]}).to_string(),String::new(),String::new()).await.unwrap();
    let wal = dir.join("open_ai_canvas.db-wal");
    let original = std::fs::read(cfg.db_path()).unwrap();
    let before = std::fs::read(&wal).unwrap();
    assert!(!before.is_empty());
    let mut m = Mcp::spawn(&["--data-dir", dir.to_str().unwrap()]);
    let tools = m.list().await;
    assert_eq!(tools.as_array().unwrap().len(), 5);
    let value = m.ok("get_canvas_summary", json!({"canvasId":"doc"})).await;
    assert_eq!(value["nodeCount"], 1);
    assert_eq!(value["title"], "只读画布");
    m.reject_local().await;
    m.finish().await;
    assert_eq!(std::fs::read(&wal).unwrap(), before);
    assert_eq!(std::fs::read(cfg.db_path()).unwrap(), original);
    db.pool().close().await;
    let original = std::fs::read(cfg.db_path()).unwrap();
    let mut m = Mcp::spawn(&["--data-dir", dir.to_str().unwrap()]);
    assert_eq!(m.ok("list_canvases", json!({})).await[0]["id"], "doc");
    m.finish().await;
    assert!(std::fs::read(cfg.db_path()).unwrap() == original);
    std::fs::remove_dir_all(dir).unwrap();
}

impl Mcp {
    async fn reject_local(&mut self) {
        let reply = self
            .send(
                "tools/call",
                json!({"name":"canvas.create","arguments":{"title":"不能写入"}}),
            )
            .await;
        assert!(reply["error"].is_object())
    }
}

#[tokio::test]
async fn missing_base_mixed_mode_or_bad_credentials_never_fall_back_to_local_database() {
    let dir = temp("不存在");
    let path = dir.to_str().unwrap();
    for args in [
        vec![],
        vec!["--data-dir", path],
        vec!["--api-base", "http://127.0.0.1/api"],
        vec!["--api-base", "http://127.0.0.1/api", "--client-id", "id"],
        vec!["--client-id", "client", "--data-dir", path],
        vec![
            "--api-base",
            "http://127.0.0.1/api",
            "--client-id",
            "client",
            "--data-dir",
            path,
        ],
        vec!["--client-token", SECRET],
    ] {
        let command = Command::new(APP)
            .args(args)
            .env_remove("BEEFTV_CLIENT_TOKEN")
            .env("CANVAS_BACKEND_DATA_DIR", path)
            .output()
            .await
            .unwrap();
        assert!(!command.status.success());
        assert!(command.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&command.stderr).contains(SECRET));
    }
    for api in [
        "http://example.invalid/api",
        "https://user:pass@host.invalid/api",
        "https://host.invalid/../api",
        "https://host.invalid/prefix//api",
        "https://host.invalid/api?token=bad",
        "https://host.invalid/api#secret",
        "https://host.invalid/%2e%2e/api",
        "https://host.invalid/other",
    ] {
        assert!(beeftv_mcp::remote::Remote::new(api, CLIENT, SECRET.to_owned(), false, false).is_err());
    }
    for api in [
        "http://localhost/api",
        "http://[::1]:8080/api",
        "https://example.invalid/prefix/api/",
    ] {
        assert!(beeftv_mcp::remote::Remote::new(api, CLIENT, SECRET.to_owned(), false, false).is_ok());
    }
    assert!(!dir.exists());
}
