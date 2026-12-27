//! The operation API is exercised through the real gateway and SQLite receipts.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Method, Request},
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo, repo_turns};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;
#[path = "support/assistant.rs"]
mod assistant_ui;
#[path = "operations_api/effects.rs"]
mod effects;
#[path = "operations_api/media.rs"]
mod media;
#[path = "operations_api/assistant_outputs.rs"]
mod assistant_outputs;

struct Workspace {
    db: Database,
    app: Router,
    user: String,
    owner: String,
}
type Headers = Vec<(&'static str, String)>;
impl Workspace {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-operation-test-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        beeftv_ops::ensure_owner_token(&dir).unwrap();
        let owner = std::fs::read_to_string(dir.join("agent_owner_token")).unwrap();
        let user = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let text_replay = TextReplayHub::new();
        let storage = LocalResourceStore::from_data_dir(&dir);
        let plugin_registry = PluginRegistry::with_builtins();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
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
            storage,
            plugin_registry,
            worker,
            agent,
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });
        Self {
            db,
            user,
            app,
            owner,
        }
    }
    async fn send(&self, h: &[(&str, String)], path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = Request::builder()
            .method(if body.is_some() {
                Method::POST
            } else {
                Method::GET
            })
            .uri(format!("/api/ops{path}"));
        for (key, value) in h {
            request = request.header(*key, value);
        }
        let req = if let Some(body) = body {
            request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        } else {
            request.body(Body::empty()).unwrap()
        };
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let data = to_bytes(res.into_body(), 16 << 20).await.unwrap();
        let body: Value =
            serde_json::from_slice(&data).unwrap_or_else(|_| panic!("{path} returned {status}"));
        (status.as_u16(), body)
    }
    fn owner(&self) -> Headers {
        vec![("x-beeftv-owner", self.owner.clone())]
    }
    async fn client(&self, mode: &str, approval: &str) -> Headers {
        let (code, body) = self
            .send(
                &self.owner(),
                "/clients",
                Some(json!({"mode":mode,"label":"test","approvalMode":approval})),
            )
            .await;
        assert_eq!(code, 200, "{body}");
        vec![
            (
                "x-beeftv-client",
                text(&body["data"]["client"], "id").to_owned(),
            ),
            (
                "authorization",
                format!("Bearer {}", text(&body["data"], "token")),
            ),
        ]
    }
    async fn run(
        &self,
        h: &[(&str, String)],
        name: &str,
        id: &str,
        params: Value,
        status: u16,
    ) -> Value {
        let payload = json!({"opId":id,"params":params});
        let (code, res) = self.send(h, &format!("/{name}"), Some(payload)).await;
        assert_eq!(code, status, "{name}: {res}");
        if code == 200 {
            assert_eq!(res["code"], 0);
            res["data"].clone()
        } else {
            res
        }
    }
    async fn canvas(&self, id: &str, nodes: Value) -> Value {
        let r = repo::create_canvas_project(
            self.db.pool(),
            &self.user,
            Some(id.into()),
            "画布".into(),
            json!({"nodes":nodes,"connections":[]}).to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
        json!(r)
    }
    async fn read(&self, id: &str) -> Value {
        self.run(&[], "canvas.get", "", json!({"canvasId":id}), 200)
            .await["result"]["canvas"]
            .clone()
    }
    async fn store(&self, id: &str, bytes: &[u8], mime: &str) -> String {
        let storage = LocalResourceStore::from_data_dir(self.db.data_dir());
        let object = storage
            .put_bytes(&self.user, id, None, Some(mime), bytes)
            .await
            .unwrap();
        let resource = repo::create_resource(
            self.db.pool(),
            &self.user,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: object.kind,
                provider: "local".into(),
                object_key: object.object_key,
                public_url: String::new(),
                mime_type: mime.into(),
                size: bytes.len() as i64,
                width: 12,
                height: 8,
                duration_ms: 1000,
                etag: String::new(),
            },
        )
        .await
        .unwrap();
        resource.id
    }
    async fn turn(&self, canvas: &str, mode: &str) -> (repo_turns::Turn, Headers) {
        let session = repo::create_agent_session(
            self.db.pool(),
            &self.user,
            "新会话".into(),
            canvas.into(),
            "local".into(),
            "offline".into(),
            100,
        )
        .await
        .unwrap();
        let request = Uuid::new_v4().to_string();
        let (turn, _) = repo_turns::begin(
            self.db.pool(),
            repo_turns::Admission {
                host_turn: None,
                user: &self.user,
                canvas,
                session: &session.id,
                request: &request,
                hash: "content",
                permission: mode,
                body: &json!({"message":"修改"}),
                continuation: "",
            },
        )
        .await
        .unwrap();
        let host = Uuid::new_v4().simple().to_string();
        std::fs::write(self.db.data_dir().join("agent_host_token"), &host).unwrap();
        let h = vec![
            ("x-beeftv-agent-token", host),
            ("x-beeftv-agent-turn", turn.id.clone()),
        ];
        (turn, h)
    }
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn png() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(12, 8)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

#[tokio::test]
async fn catalog_uses_real_principals_and_validates_before_replay() {
    let w = Workspace::new().await;
    let client = w.client("read-write", "caller").await;
    let readonly = w.client("read-only", "ask").await;
    let (_, all) = w.send(&client, "", None).await;
    let ops = all["data"]["ops"].as_array().unwrap();
    assert_eq!(ops.len(), 49);
    assert!(ops.iter().all(|v| !matches!(
        text(v, "id"),
        "conversation.message.attach"
            | "skill.publish.prepare"
            | "skill.publish.status"
            | "skill.script.run"
    )));
    assert!(
        ops.iter()
            .filter(|item| item["readOnly"] == false)
            .all(|v| {
                v["params"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("operationId"))
            })
    );
    let (_, filtered) = w.send(&readonly, "", None).await;
    let visible = filtered["data"]["ops"].as_array().unwrap();
    assert!(
        !visible.is_empty()
            && visible.len() < ops.len()
            && visible.iter().all(|op| op["readOnly"] == true)
    );
    assert_eq!(w.send(&[], "/clients", None).await.0, 403);
    let (_, clients) = w.send(&w.owner(), "/clients", None).await;
    assert!(!clients.to_string().contains("tokenHash"));
    let mut fake = client.clone();
    fake[1].1 = "Bearer wrong".into();
    assert_eq!(w.send(&fake, "", None).await.0, 403);
    let mut spoof = client.clone();
    spoof.push(("x-beeftv-agent-turn", "x".into()));
    assert_eq!(w.send(&spoof, "", None).await.0, 403);
    let mut remote = client.clone();
    remote.push(("host", "localhost.attacker.example".into()));
    assert_eq!(w.send(&remote, "", None).await.0, 403);
    let mut origin = client.clone();
    origin.extend([
        ("host", "localhost:9021".into()),
        ("origin", "http://localhost:9002".into()),
    ]);
    assert_eq!(w.send(&origin, "", None).await.0, 403);
    w.run(&client, "canvas.create", "", json!({"canvasId":"c"}), 400)
        .await;
    w.run(
        &client,
        "canvas.create",
        "other",
        json!({"canvasId":"c","operationId":"first"}),
        400,
    )
    .await;
    let first = w
        .run(
            &client,
            "canvas.create",
            "",
            json!({"canvasId":"c","operationId":"first"}),
            200,
        )
        .await;
    assert_eq!(first["revision"], 1);
    assert_eq!(first["caller"], "external");
    let replay = w
        .run(
            &client,
            "canvas.create",
            "first",
            json!({"canvasId":"c"}),
            200,
        )
        .await;
    assert_eq!(replay["replayed"], true);
    w.run(
        &client,
        "canvas.create",
        "first",
        json!({"canvasId":"other"}),
        409,
    )
    .await;
    w.run(
        &readonly,
        "canvas.create",
        "first",
        json!({"canvasId":"c"}),
        403,
    )
    .await;
    w.run(
        &client,
        "canvas.get",
        "unwanted",
        json!({"canvasId":"c"}),
        400,
    )
    .await;
    let guide = w.run(&readonly, "agent.guide", "", json!({}), 200).await;
    assert_eq!(
        guide["result"]["contentHash"],
        beeftv_core::password::sha256_hex(text(&guide["result"], "text"))
    );
    let undone = w
        .run(
            &client,
            "canvas.external.write.undo",
            "undo",
            json!({"writeOpId":"first","canvasId":"c"}),
            200,
        )
        .await;
    assert_eq!(undone["result"]["revision"], 0);
    assert_eq!(
        w.run(
            &client,
            "canvas.external.write.undo",
            "undo",
            json!({"writeOpId":"first","canvasId":"c"}),
            200
        )
        .await["replayed"],
        true
    );
    w.run(&client, "canvas.get", "", json!({"canvasId":"c"}), 404)
        .await;
}

#[tokio::test]
async fn concurrent_write_and_scoped_undo_keep_unrelated_manual_edits() {
    let w = Workspace::new().await;
    w.canvas("c", json!([{"id":"base","type":"text","title":"old"}]))
        .await;
    let c = w.client("read-write", "caller").await;
    let other = w.client("read-write", "caller").await;
    let submit = || {
        w.run(
            &c,
            "canvas.nodes.create",
            "add",
            json!({"canvasId":"c","expectedRevision":1,
        "nodes":[{"type":"image","title":"首帧","prompt":"雨"},{"type":"video","title":"运动"}]}),
            200,
        )
    };
    let (a, b) = tokio::join!(submit(), submit());
    assert_ne!(a["replayed"], b["replayed"]);
    assert_eq!(a["result"]["created"].as_array().unwrap().len(), 2);
    w.run(
        &[],
        "canvas.node.update",
        "manual",
        json!({"canvasId":"c","expectedRevision":2,"nodeId":"base","patch":{"content":"手改"}}),
        200,
    )
    .await;
    let (_, writes) = w.send(&[], "/external-writes?canvasId=c", None).await;
    assert_eq!(writes["data"]["writes"].as_array().unwrap().len(), 1);
    assert!(!writes.to_string().contains("beforeDocument"));
    assert_eq!(writes["data"]["writes"][0]["revisionAfter"], 2);
    let (_, foreign) = w.send(&other, "/external-writes?canvasId=c", None).await;
    assert_eq!(foreign["data"]["writes"], json!([]));
    let undo = "/external-writes/add/undo";
    assert_eq!(
        w.send(&other, undo, Some(json!({"canvasId":"c"}))).await.0,
        403
    );
    let result = w.send(&c, undo, Some(json!({"canvasId":"c"}))).await;
    assert_eq!(result.0, 200, "{}", result.1);
    assert_eq!(result.1["data"]["revision"], 4);
    let doc = w.read("c").await;
    assert_eq!(doc["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(doc["nodes"][0]["metadata"]["content"], "手改");
    assert_eq!(w.send(&c, undo, Some(json!({"canvasId":"c"}))).await.0, 409);
    assert_eq!(
        w.run(
            &c,
            "canvas.external.write.list",
            "",
            json!({"canvasId":"c"}),
            200
        )
        .await["result"]["writes"][0]["undone"],
        true
    );
    w.run(
        &c,
        "canvas.node.update",
        "rename",
        json!({"canvasId":"c","expectedRevision":4,"nodeId":"base","patch":{"title":"外部"}}),
        200,
    )
    .await;
    w.run(
        &[],
        "canvas.node.update",
        "latest",
        json!({"canvasId":"c","expectedRevision":5,"nodeId":"base","patch":{"title":"新"}}),
        200,
    )
    .await;
    let error = w
        .send(
            &c,
            "/external-writes/rename/undo",
            Some(json!({"canvasId":"c"})),
        )
        .await;
    assert_eq!(error.0, 409);
    assert_eq!(error.1["reason"], "canvas_changed_since_write");
    assert_eq!(w.read("c").await["nodes"][0]["title"], "新");
}
