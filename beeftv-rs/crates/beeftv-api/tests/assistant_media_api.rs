//! 真实 UI 授权、助手 HTTP、持久化轮次和本地模型 HTTP 的联合验证。
#[path = "support/assistant.rs"]
mod assistant;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_core::model_config;
use beeftv_db::{
    Database, DbConfig, repo,
    repo_skill_context::{Pin, publication},
};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Cursor, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tower::ServiceExt;
use uuid::Uuid;

type ModelCall = (Value, oneshot::Sender<&'static str>);
async fn next(calls: &mut mpsc::Receiver<ModelCall>) -> ModelCall {
    tokio::time::timeout(Duration::from_secs(8), calls.recv())
        .await
        .expect("未发出模型调用")
        .unwrap()
}
async fn gateway() -> (
    String,
    mpsc::Receiver<ModelCall>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel::<ModelCall>(4);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(v): Json<Value>| async move {
            let (go, wait) = oneshot::channel();
            tx.send((v, go)).await.unwrap();
            let text = wait.await.unwrap();
            let frame = json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]});
            (
                [("content-type", "text/event-stream")],
                format!("data: {frame}\n\ndata: [DONE]\n\n"),
            )
        }),
    );
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, rx, handle)
}

fn picture(n: u8) -> Vec<u8> {
    let mut raw = Cursor::new(vec![]);
    image::RgbImage::from_pixel(5, 3, image::Rgb([n, 21, 80]))
        .write_to(&mut raw, image::ImageFormat::Png)
        .unwrap();
    raw.into_inner()
}

fn pictures(request: &Value) -> Vec<Vec<u8>> {
    let content = &request["messages"].as_array().unwrap().last().unwrap()["content"];
    content
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["image_url"]["url"].as_str())
        .map(|url| {
            STANDARD
                .decode(url.strip_prefix("data:image/png;base64,").unwrap())
                .unwrap()
        })
        .collect()
}

async fn submit(app: &Router, path: &str, body: Value) -> Response {
    let url = format!("/api/assistant/{path}");
    let req = if body.is_null() {
        Request::get(url).body(Body::empty()).unwrap()
    } else {
        Request::post(url)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    app.clone().oneshot(req).await.unwrap()
}
async fn api(app: &Router, path: &str, body: Value) -> Value {
    let resp = submit(app, path, body).await;
    let status = resp.status();
    let raw = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["code"], 0, "{v}");
    v["data"].clone()
}
async fn end(resp: Response) -> Value {
    let raw = tokio::time::timeout(Duration::from_secs(8), to_bytes(resp.into_body(), 1 << 20))
        .await
        .unwrap()
        .unwrap();
    let lines = std::str::from_utf8(&raw).unwrap();
    let v: Value = serde_json::from_str(lines.lines().last().unwrap()).unwrap();
    assert_eq!(v["type"], "turn_end", "{lines}");
    assert!(v["error"].is_null(), "{v}");
    v
}

async fn asset(db: &Database, user: &str, key: &str, kind: &str, data: Value) {
    repo::upsert_asset(
        db.pool(),
        user,
        key,
        kind.into(),
        "material".into(),
        "confirmed".into(),
        format!("素材 {key}"),
        String::new(),
        String::new(),
        json!({"id":key,"kind":kind,"data":data}).to_string(),
    )
    .await
    .unwrap();
}
fn photo(id: &str) -> Value {
    json!({"resourceId":id,"assetId":format!("asset_{id}"),"kind":"image","name":format!("{id}.png"),
        "mimeType":"","bytes":0,"purpose":"analysis"})
}
async fn data(db: &Database, user: &str, storage: &LocalResourceStore) -> Value {
    for (key, n) in [("first", 15), ("second", 227)] {
        let file = storage
            .put_bytes(user, key, None, Some("image/png"), &picture(n))
            .await
            .unwrap();
        repo::create_resource(
            db.pool(),
            user,
            repo::CreateResourceInput {
                id: Some(key.into()),
                kind: "image".into(),
                provider: "local".into(),
                object_key: file.object_key,
                public_url: String::new(),
                mime_type: file.mime_type,
                size: file.size,
                width: 5,
                height: 3,
                duration_ms: 0,
                etag: file.etag,
            },
        )
        .await
        .unwrap();
        asset(
            db,
            user,
            &format!("asset_{key}"),
            "image",
            json!({"storageKey":format!("resource:{key}")}),
        )
        .await;
    }
    asset(db, user, "script", "text", json!({"content":"山顶的风声"})).await;
    asset(
        db,
        "other",
        "restricted",
        "text",
        json!({"content":"其他人的资料"}),
    )
    .await;
    for (key, nodes) in [
        ("current", json!([])),
        (
            "other_scene",
            json!([{"type":"text","id":"ref","metadata":{"content":"黎明的雾气"}}]),
        ),
    ] {
        repo::create_canvas_project(
            db.pool(),
            user,
            Some(key.into()),
            "镜头".into(),
            json!({"nodes":nodes}).to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
    }
    let docs = BTreeMap::from([(
        "SKILL.md".to_owned(),
        b"# Review\n\nObserve the cold light.".to_vec(),
    )]);
    let skill = publication::create(db, user, Some("current"), "构图参考", "构图分析", docs)
        .await
        .unwrap();
    Pin::parse(&skill).unwrap().identity()
}

#[tokio::test]
async fn assistant_steer_sends_the_new_picture_and_retains_the_original_without_reordering_history()
{
    let (base, mut calls, server) = gateway().await;
    let dir = std::env::temp_dir().join(format!("beeftv-personal-chat-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let storage = LocalResourceStore::from_data_dir(&dir);
    let pin = data(&db, &workspace, &storage).await;
    let revision = model_config::load(&dir).unwrap().revision;
    model_config::save(&dir,json!({"textModel":"local::assistant-fixture","channels":[{"id":"local","name":"本地测试",
        "baseUrl":base,"apiKey":"fixture-assistant-private","enabled":true,"models":["assistant-fixture"]}]}),revision).unwrap();
    let text_replay = TextReplayHub::new();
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
        storage,
        text_replay,
        plugin_registry,
        worker: worker.clone(),
        agent: AgentRuntime::new(WorkspaceOps::new(
            db.clone(),
            workspace,
            Some(worker.clone()),
        )),
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    });
    let app = assistant::authenticated(app, &dir, None).await;
    let session = api(
        &app,
        "sessions",
        json!({"canvasId":"current","title":"片段分析"}),
    )
    .await;
    let sid = &session["sessionId"];
    let history = "history?canvasId=current";
    let body = json!({"canvasId":"current","requestId":"inspect_first","sessionId":sid,"message":"分析画面",
        "attachments":[photo("first")],"references":[{"kind":"asset","id":"script"}]});
    for candidate in [
        json!({"canvasId":"current","sessionId":sid,"message":"file:///etc/passwd"}),
        json!({"canvasId":"current","sessionId":sid,"message":"读取","references":[{"kind":"asset","id":"restricted"}]}),
    ] {
        let refused = submit(&app, "chat", candidate).await;
        assert!(refused.status().is_client_error());
        assert_eq!(refused.headers()["x-beeftv-turn-admission"], "rejected");
    }
    let response = submit(&app, "chat", body.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let (initial, release) = next(&mut calls).await;
    assert_eq!(pictures(&initial), [picture(15)]);
    assert!(initial.to_string().contains("山顶的风声"));
    let active = api(&app, history, Value::Null).await;
    assert_eq!(
        active["active"]["attachments"][0]["resourceId"], "first",
        "{active}"
    );
    let changed=submit(&app,"steer",json!({"canvasId":"current","sessionId":sid,"message":"不可接受",
        "attachments":[{"resourceId":"first","assetId":"asset_second","kind":"image","purpose":"analysis"}]})).await;
    assert!(changed.status().is_client_error());
    let ack=api(&app,"steer",json!({"canvasId":"current","sessionId":sid,"message":"",
        "attachments":[photo("second")],"references":[{"kind":"canvas","id":"other_scene"}],"skills":[pin]})).await;
    assert_eq!(ack["accepted"], true);
    release.send("已被补充替代").unwrap();
    let (both, finish) = next(&mut calls).await;
    assert_eq!(pictures(&both), [picture(15), picture(227)]);
    assert!(both.to_string().contains("黎明的雾气"));
    assert!(
        both["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Observe the cold light.")
    );
    finish.send("两图已对比").unwrap();
    let answer = end(response).await;
    assert_eq!(answer["reply"], "两图已对比");
    let saved = api(&app, history, Value::Null).await;
    let original = &saved["turns"][0];
    assert_eq!(original["attachments"][0]["resourceId"], "first", "{saved}");
    let extra = &original["supplementInputs"][0];
    assert_eq!(extra["attachments"][0]["resourceId"], "second");
    assert_eq!(extra["attachments"][0]["bytes"], picture(227).len());
    assert_eq!(extra["attachments"][0]["mimeType"], "image/png");
    assert_eq!(extra["skills"][0]["skillId"], pin["skillId"]);
    assert_eq!(extra["message"], "");
    assert_eq!(original["supplementInputs"].as_array().unwrap().len(), 1);
    assert!(!saved.to_string().contains("base64"));
    assert!(!saved.to_string().contains("fixture-assistant-private"));
    assert!(!saved.to_string().contains("已被补充替代"));
    assert_eq!(
        end(submit(&app, "chat", body.clone()).await).await["turnId"],
        answer["turnId"]
    );
    let mut another = body;
    another["requestId"] = json!("inspect_second");
    another["attachments"] = json!([photo("second")]);
    let response = submit(&app, "chat", another).await;
    let (changed, finish) = next(&mut calls).await;
    assert_eq!(pictures(&changed), [picture(227)]);
    finish.send("第二张已分析").unwrap();
    assert_eq!(end(response).await["reply"], "第二张已分析");
    let last = api(&app, history, Value::Null).await;
    assert_eq!(last["turns"].as_array().unwrap().len(), 2);
    assert_eq!(last["turns"][0]["attachments"], original["attachments"]);
    assert_eq!(last["turns"][1]["attachments"][0]["resourceId"], "second");
    assert!(calls.try_recv().is_err());
    worker.shutdown();
    server.abort();
    db.pool().close().await;
    std::fs::remove_dir_all(dir).unwrap();
}
