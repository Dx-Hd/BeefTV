#[allow(dead_code)]
mod support;
#[path = "team_ai/legacy.rs"]
mod legacy;
#[path = "team_ai/skill_context.rs"]
mod skill_context;

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
    routing::post,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo, repo_team_ai};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{create_team, register, request};
use tower::ServiceExt;
use uuid::Uuid;

const MODEL: &str = "studio::script";
const SECRET: &str = "loopback-fixture-only";
struct Fixture {
    s: AppState,
    app: Router,
    account: String,
    token: String,
    path: PathBuf,
    seen: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        self.s.worker.shutdown();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
fn field(v: &Value, k: &str) -> String {
    v[k].as_str()
        .unwrap_or_else(|| panic!("missing {k} {v}"))
        .to_owned()
}
async fn ok(app: &Router, token: &str, method: Method, path: &str, body: Value) -> Value {
    let (status, response) =
        request(app, method, path, token, (!body.is_null()).then_some(body)).await;
    assert_eq!(status, StatusCode::OK, "{path} {response}");
    assert_eq!(response["code"], 0, "{response}");
    assert!(!response.to_string().contains(SECRET));
    response["data"].clone()
}
async fn post_ok(app: &Router, t: &str, path: &str, body: Value) -> Value {
    ok(app, t, Method::POST, path, body).await
}
async fn get(app: &Router, t: &str, path: &str) -> Value {
    ok(app, t, Method::GET, path, Value::Null).await
}
async fn deny(app: &Router, t: &str, method: Method, path: &str, body: Value) {
    let (status, v) = request(app, method, path, t, (!body.is_null()).then_some(body)).await;
    assert!(status.is_client_error(), "{path}: {status} {v}");
    assert_ne!(v["code"], 0);
}
async fn fixture() -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let fake=Router::new().route("/v1/chat/completions",post(move |headers:HeaderMap,Json(v):Json<Value>|{
        let record=record.clone();
        async move {
            assert_eq!(headers["authorization"],format!("Bearer {SECRET}"));
            assert_eq!(v["model"],"script");
            record.lock().unwrap().push(v.clone());
            let calls=v["messages"].as_array().unwrap();
            let has_tools=v["tools"].as_array().is_some_and(|tools|!tools.is_empty());
            let message=if has_tools && !calls.iter().any(|c|c["role"]=="tool"){
                json!({"role":"assistant","content":null,"tool_calls":[{"id":"read_1","type":"function","function":{
                    "name":"canvas_get","arguments":"{\"canvasId\":\"doc\"}"}}]})
            }else{
                let text=if has_tools {"已读取画布。".to_owned()}
                else if v.to_string().contains("plotDescription"){json!({"rows":[{"plotDescription":"雨落窗台","durationSeconds":5,"dialogue":"回家吧","assetBindings":[{"nodeId":"foreign","role":"prop"}]}]}).to_string()}
                else{"灯亮了".to_owned()};
                json!({"role":"assistant","content":text})
            };
            Json(json!({"choices":[{"index":0,"finish_reason":if message["tool_calls"].is_array(){"tool_calls"}else{"stop"},"message":message}]}))
        }
    }));
    let server = tokio::spawn(async move {
        axum::serve(listener, fake).await.unwrap();
    });
    let path = std::env::temp_dir().join(format!("beeftv-team-ai-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig {
        data_dir: path.clone(),
        dsn: Some("sqlite::memory:".into()),
    })
    .await
    .unwrap();
    db.ensure_core_tables().await.unwrap();
    let workspace_id = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&path);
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
        workspace_id.clone(),
        Some(worker.clone()),
    ));
    let s = AppState {
        db,
        workspace_id,
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig {
            require_auth: true,
            ..SecurityConfig::default()
        },
        rate_limiter: RateLimiter::new(),
    };
    let app = build_router(s.clone());
    let account = register(&app, "owner").await;
    let token = create_team(&app, &account, "制片组").await;
    let me = get(&app, &token, "/api/team/me").await;
    let team = field(&me, "teamId");
    post_ok(
        &app,
        &account,
        &format!("/api/team/account/point-admin/teams/{team}/points/grants"),
        json!({"amount":100,"operationId":"grant"}),
    )
    .await;
    ok(&app,&account,Method::PUT,"/api/system-config/workspace/model-config",json!({"expectedRevision":1,"config":{"channels":[{
        "id":"studio","baseUrl":endpoint,"apiKey":SECRET,"enabled":true,"models":["script"],"apiFormat":"openai",
        "modelProfiles":[{"model":"script","capability":"text","protocol":"chat-completion"}]
    }]}})).await;
    ok(
        &app,
        &account,
        Method::PUT,
        "/api/system-config/settings/text-point-rates",
        json!({"revision":0,
        "items":[{"modelKey":MODEL,"maxOutputTokens":500,"pointsPerCall":3}]}),
    )
    .await;
    post_ok(&app,&token,"/api/team/canvases",json!({"document":{"id":"doc","revision":0,"title":"片场",
        "nodes":[
            {"id":"style","type":"text","metadata":{"workflowKind":"styleboard","stylePresetId":"cinema","content":"低角度自然光"}},
            {"id":"board","type":"script","metadata":{"model":MODEL,"composerContent":"她在窗前转身","storyboardShotCount":"1","storyboardShotDuration":"5",
                "storyboard":{"rows":[{"id":"old","plotDescription":"原分镜"}]}}},
            {"id":"src","type":"text","title":"原文","metadata":{"content":"窗外在下雨","apiKey":"test-do-not-share"}},
            {"id":"dst","type":"text","metadata":{"model":MODEL,"prompt":"续写 @[node:src]"}}
        ],"connections":[{"id":"edge","fromNodeId":"src","toNodeId":"dst"},{"id":"former","fromNodeId":"board","toNodeId":"src","fromHandleId":"row:old"}]
    }})).await;
    Fixture {
        s,
        app,
        account,
        token,
        path,
        seen,
        server,
    }
}

async fn wait_status(f: &Fixture, path: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let v = get(&f.app, &f.token, path).await;
            if !matches!(v["taskStatus"].as_str(), Some("running" | "queued")) {
                assert_eq!(v["taskStatus"], "succeeded", "{v}");
                return v;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn text_binding_and_storyboard_application_use_paid_original_once() {
    let f = fixture().await;
    let (a, t) = (&f.app, &f.token);
    let text = post_ok(
        a,
        t,
        "/api/team/text-generation/quote",
        json!({"canvasId":"doc","nodeId":"dst","maxOutputTokens":400}),
    )
    .await;
    assert!(field(&text, "effectivePrompt").contains("窗外在下雨"));
    let req = json!({"canvasId":"doc","nodeId":"dst","maxOutputTokens":400,"operationId":"text-1","canvasRevision":1,
        "configRevision":text["configRevision"],"rateRevision":text["pricing"]["rateRevision"],"referenceFingerprint":text["referenceFingerprint"]});
    let mut wrong = req.clone();
    wrong["referenceFingerprint"] = json!("wrong");
    deny(
        a,
        t,
        Method::POST,
        "/api/team/text-generation/submit",
        wrong,
    )
    .await;
    let job = post_ok(a, t, "/api/team/text-generation/submit", req.clone()).await;
    assert_eq!(
        post_ok(a, t, "/api/team/text-generation/submit", req).await["replayed"],
        true
    );
    let task = field(&job["charge"], "taskId");
    let path = format!("/api/team/text-generation/task/{task}");
    let done = wait_status(&f, &path).await;
    assert_eq!(done["charge"]["status"], "settled");
    let recovered = post_ok(a, t, &format!("{path}/recover"), Value::Null).await;
    assert_eq!(recovered["text"], "灯亮了");
    let doc = get(a, t, "/api/team/canvases/doc").await;
    assert_eq!(doc["nodes"][3]["metadata"]["content"], "灯亮了", "{doc}");
    let q = post_ok(
        a,
        t,
        "/api/team/storyboard-generation/quote",
        json!({"canvasId":"doc","nodeId":"board","modelKey":MODEL,"maxOutputTokens":500}),
    )
    .await;
    let b = json!({"canvasId":"doc","nodeId":"board","modelKey":MODEL,"maxOutputTokens":500,"operationId":"story-1",
        "canvasRevision":q["canvasRevision"],"configRevision":q["configRevision"],"rateRevision":q["pricing"]["rateRevision"],
        "contextHash":q["contextHash"],"rowsHash":q["rowsHash"],"confirmation":q["confirmation"],"confirmed":true,"confirmedPoints":3});
    let mut wrong = b.clone();
    wrong["confirmedPoints"] = json!(1);
    deny(
        a,
        t,
        Method::POST,
        "/api/team/storyboard-generation/submit",
        wrong,
    )
    .await;
    post_ok(a, t, "/api/team/storyboard-generation/submit", b.clone()).await;
    let status = "/api/team/storyboard-generation/by-operation/story-1";
    let v = wait_status(&f, status).await;
    assert_eq!(v["receipt"]["appliedRevision"], 0);
    assert_eq!(v["resultAvailable"], true);
    let original = get(a, t, "/api/team/canvases/doc").await;
    assert_eq!(
        original["nodes"][1]["metadata"]["storyboard"]["rows"][0]["id"],
        "old"
    );
    let apply = format!("{status}/apply");
    deny(a, t, Method::POST, &apply, json!({"canvasRevision":1})).await;
    let expected = json!({"canvasRevision":original["revision"]});
    let receipt = post_ok(a, t, &apply, expected.clone()).await;
    assert_eq!(receipt["replayed"], false);
    assert_eq!(post_ok(a, t, &apply, expected).await["replayed"], true);
    assert_eq!(
        post_ok(a, t, "/api/team/storyboard-generation/submit", b).await["replayed"],
        true
    );
    let applied = get(a, t, "/api/team/canvases/doc").await;
    let row = &applied["nodes"][1]["metadata"]["storyboard"]["rows"][0];
    assert_eq!(row["dialogue"], "回家吧");
    assert_eq!(row["assetBindings"], json!([]));
    assert_eq!(applied["connections"].as_array().unwrap().len(), 1);
    assert_eq!(applied["revision"], receipt["receipt"]["appliedRevision"]);
    assert_eq!(
        get(a, t, "/api/team/points").await["account"]["balance"],
        94
    );
    assert_eq!(f.seen.lock().unwrap().len(), 2);
}

async fn join(f: &Fixture, login: &str, role: &str) -> Value {
    let other = register(&f.app, login).await;
    let invite = post_ok(
        &f.app,
        &f.token,
        "/api/team/invitations",
        json!({"role":role,"hours":24}),
    )
    .await;
    post_ok(
        &f.app,
        &other,
        "/api/team/account/join",
        json!({"invitation":invite["code"]}),
    )
    .await
}

#[tokio::test]
async fn grants_are_member_specific_versioned_and_checked_again_at_submission() {
    let f = fixture().await;
    let (a, t) = (&f.app, &f.token);
    let other = join(&f, "story-editor", "editor").await;
    let editor = field(&other, "session");
    let member = field(&other["member"], "id");
    let team = field(&other["member"], "teamId");
    let skill = post_ok(
        a,
        &f.account,
        "/api/skills",
        json!({"skillName":"叙事节奏","description":"对白节奏","instruction":"在对白后停顿"}),
    )
    .await;
    let skill_id = field(&skill["skill"], "skillId");
    let candidates = "/api/team/skills/candidates";
    let catalog = "/api/team/skills/catalog";
    let grants = "/api/team/skills/grants";
    let item = get(a, t, candidates).await["skills"][0].clone();
    assert_eq!(item["skillId"], skill_id);
    assert!(item.get("instruction").is_none());
    assert_eq!(get(a, &editor, catalog).await["skills"], json!([]));
    deny(a, &editor, Method::GET, candidates, Value::Null).await;
    let mutation = json!({"memberId":member,"skillId":skill_id,"versionId":item["versionId"],"contentHash":item["contentHash"],"expectedRevision":0});
    let mut stale = mutation.clone();
    stale["contentHash"] = json!("0".repeat(64));
    deny(a, t, Method::POST, grants, stale).await;
    deny(a, &editor, Method::POST, grants, mutation.clone()).await;
    let got = post_ok(a, t, grants, mutation.clone()).await;
    assert_eq!(got["skill"]["revision"], 1);
    deny(a, t, Method::POST, grants, mutation.clone()).await;
    assert_eq!(get(a, &editor, catalog).await["skills"][0]["active"], true);
    let mention = format!("@[skill:{skill_id}]");
    assert!(
        repo_team_ai::resolve_skills(&f.s.db, &team, &member, &mention)
            .await
            .unwrap().0
            .contains("在对白后停顿")
    );
    let mut doc = get(a, t, "/api/team/canvases/doc").await;
    doc["nodes"][1]["metadata"]["composerContent"] = json!(format!("雨后街头 @[skill:{skill_id}]"));
    ok(
        a,
        t,
        Method::PUT,
        "/api/team/canvases/doc",
        json!({"revision":1,"document":{"nodes":doc["nodes"]}}),
    )
    .await;
    let q = post_ok(
        a,
        &editor,
        "/api/team/storyboard-generation/quote",
        json!({"canvasId":"doc","nodeId":"board","modelKey":MODEL,"maxOutputTokens":500}),
    )
    .await;
    let revoke = json!({"memberId":member,"skillId":skill_id,"expectedRevision":1});
    let path = format!("{grants}/revoke");
    post_ok(a, t, &path, revoke.clone()).await;
    deny(a, t, Method::POST, &path, revoke).await;
    assert!(
        repo_team_ai::resolve_skills(&f.s.db, &team, &member, &mention)
            .await
            .is_err()
    );
    assert_eq!(get(a, &editor, catalog).await["skills"], json!([]));
    assert_eq!(
        get(a, t, &format!("/api/team/skills/members/{member}")).await["skills"][0]["revision"],
        2
    );
    deny(a,&editor,Method::POST,"/api/team/storyboard-generation/submit",json!({
        "canvasId":"doc","nodeId":"board","modelKey":MODEL,"maxOutputTokens":500,"operationId":"revoked",
        "canvasRevision":q["canvasRevision"],"configRevision":q["configRevision"],"rateRevision":q["pricing"]["rateRevision"],
        "contextHash":q["contextHash"],"rowsHash":q["rowsHash"],"confirmation":q["confirmation"],"confirmed":true,"confirmedPoints":3
    })).await;
    let mut renew = mutation;
    renew["expectedRevision"] = json!(2);
    post_ok(a, t, grants, renew).await;
    let updated = ok(
        a,
        &f.account,
        Method::PUT,
        &format!("/api/skills/{skill_id}"),
        json!({"skillName":"叙事节奏","description":"对白节奏","instruction":"另一版本的节奏"}),
    )
    .await;
    assert_eq!(updated["skill"]["skillId"], skill_id);
    assert_ne!(updated["skill"]["versionId"], item["versionId"]);
    assert!(
        repo_team_ai::resolve_skills(&f.s.db, &team, &member, &mention)
            .await
            .is_err()
    );
    let other_team = create_team(a, &f.account, "另一团队").await;
    deny(
        a,
        &other_team,
        Method::GET,
        &format!("/api/team/skills/members/{member}"),
        Value::Null,
    )
    .await;
    assert!(f.seen.lock().unwrap().is_empty());
}
async fn turn(a: &Router, t: &str, permission: &str) -> String {
    let out = post_ok(
        a,
        t,
        "/api/team/assistant/turns",
        json!({"canvasId":"doc","permission":permission}),
    )
    .await;
    let id = field(&out, "turnId");
    assert_eq!(id.len(), 48);
    format!("/api/team/assistant/turns/{id}")
}

#[tokio::test]
async fn assistant_tools_recheck_scope_and_revision_with_atomic_receipts() {
    let f = fixture().await;
    let (a, t) = (&f.app, &f.token);
    let viewer = field(&join(&f, "observer", "viewer").await, "session");
    let readonly = turn(a, &viewer, "read").await;
    deny(
        a,
        &viewer,
        Method::POST,
        "/api/team/assistant/turns",
        json!({"permission":"edit","canvasId":"doc"}),
    )
    .await;
    let desc = get(a, &viewer, &readonly).await;
    assert_eq!(desc["tools"].as_array().unwrap().len(), 2);
    let edit = turn(a, t, "edit").await;
    deny(a, &viewer, Method::GET, &edit, Value::Null).await;
    let tools = format!("{edit}/tools");
    let read = post_ok(
        a,
        t,
        &tools,
        json!({"operation":"canvas.get","params":{"canvasId":"doc"}}),
    )
    .await;
    assert!(!read.to_string().contains("test-do-not-share"));
    deny(
        a,
        t,
        Method::POST,
        &tools,
        json!({"operation":"canvas.get","params":{"canvasId":"another"}}),
    )
    .await;
    deny(
        a,
        t,
        Method::POST,
        &tools,
        json!({"operation":"asset.get","params":{"assetId":"foreign"}}),
    )
    .await;
    deny(
        a,
        t,
        Method::POST,
        &tools,
        json!({"operation":"task.create","params":{"canvasId":"doc"}}),
    )
    .await;
    let request = json!({"operation":"canvas.node.update","operationId":"op-write",
        "params":{"canvasId":"doc","expectedRevision":1,"nodeId":"src","patch":{"content":"已复核的内容"}}});
    deny(
        a,
        &viewer,
        Method::POST,
        &format!("{readonly}/tools"),
        request.clone(),
    )
    .await;
    let r = post_ok(a, t, &tools, request.clone()).await;
    assert_eq!(r["result"]["revision"], 2);
    assert_eq!(
        post_ok(a, t, &tools, request.clone()).await["replayed"],
        true
    );
    let mut edited = request.clone();
    edited["params"]["patch"]["content"] = json!("同号篡改");
    deny(a, t, Method::POST, &tools, edited).await;
    let create = json!({"operation":"canvas.nodes.create","operationId":"create",
        "params":{"canvasId":"doc","expectedRevision":2,"nodes":[{"type":"text","title":"尾声","prompt":"退场"}]}});
    let made = post_ok(a, t, &tools, create).await;
    let new_id = field(&made["result"]["created"][0], "id");
    post_ok(
        a,
        t,
        &tools,
        json!({"operation":"canvas.edge.create","operationId":"link","params":{
        "canvasId":"doc","expectedRevision":3,"fromNodeId":"dst","toNodeId":new_id}}),
    )
    .await;
    deny(
        a,
        t,
        Method::POST,
        &tools,
        json!({"operation":"canvas.edge.create","operationId":"cycle","params":{
        "canvasId":"doc","expectedRevision":4,"fromNodeId":new_id,"toNodeId":"src"}}),
    )
    .await;
    post_ok(
        a,
        t,
        &tools,
        json!({"operation":"canvas.node.delete","operationId":"remove","params":{
        "canvasId":"doc","expectedRevision":4,"nodeId":new_id}}),
    )
    .await;
    let doc = get(a, t, "/api/team/canvases/doc").await;
    assert_eq!(doc["revision"], 5);
    assert_eq!(doc["nodes"][2]["metadata"]["content"], "已复核的内容");
    assert_eq!(doc["connections"].as_array().unwrap().len(), 2);
    post_ok(a, t, &format!("{edit}/end"), json!({})).await;
    let receipt = post_ok(
        a,
        t,
        &format!("{edit}/receipt"),
        json!({"operationId":"op-write"}),
    )
    .await;
    assert_eq!(receipt["payloadHash"], r["payloadHash"]);
    deny(a, t, Method::POST, &tools, request).await;
}

#[tokio::test]
async fn assistant_manual_reservations_refund_unsent_and_dispatch_once() {
    let f = fixture().await;
    let (a, t) = (&f.app, &f.token);
    let turn = turn(a, t, "read").await;
    let path = |action: &str| format!("{turn}/model/{action}");
    for call in ["cancel", "dispatch"] {
        let req = json!({"callId":call,"modelKey":MODEL,"prompt":"续写","canvasRevision":1,"maxOutputTokens":200});
        let q = post_ok(a, t, &path("quote"), req.clone()).await;
        let mut body = json!({"request":req,"confirmation":q});
        deny(a, t, Method::POST, &path("reserve"), body.clone()).await;
        let mut mismatch = body.clone();
        mismatch["confirmation"]["points"] = json!(1);
        deny(a, t, Method::POST, &path("confirm-quote"), mismatch).await;
        body["confirmation"] = post_ok(a, t, &path("confirm-quote"), body.clone()).await;
        let held = post_ok(a, t, &path("reserve"), body.clone()).await;
        assert_eq!(held["state"], "ready");
        assert_eq!(
            post_ok(a, t, &path("reserve"), body.clone()).await["replayed"],
            true
        );
        assert_eq!(
            get(a, t, "/api/team/points").await["account"]["balance"],
            97
        );
        assert!(f.seen.lock().unwrap().is_empty());
        if call == "cancel" {
            post_ok(a, t, &path("cancel"), json!({"callId":call})).await;
            assert_eq!(
                get(a, t, "/api/team/points").await["account"]["balance"],
                100
            );
        } else {
            for _ in 0..2 {
                let (status, raw) =
                    request(a, Method::POST, &path("dispatch"), t, Some(body.clone())).await;
                assert_eq!(status, StatusCode::OK, "{raw}");
                assert_eq!(raw["choices"][0]["message"]["content"], "灯亮了");
            }
        }
    }
    let calls = get(a, t, &path("calls")).await;
    assert_eq!(calls["calls"][0]["chargeStatus"], "refunded");
    assert_eq!(calls["calls"][1]["chargeStatus"], "settled");
    assert_eq!(f.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn assistant_stream_pauses_each_step_and_history_is_per_member() {
    let f = fixture().await;
    let (a, t) = (&f.app, &f.token);
    let base = "/api/team/assistant";
    let sessions = format!("{base}/sessions");
    let sid = field(
        &post_ok(a, t, &sessions, json!({"canvasId":"doc"})).await,
        "sessionId",
    );
    let other = field(&join(&f, "editor", "editor").await, "session");
    deny(
        a,
        &other,
        Method::POST,
        &format!("{sessions}/activate"),
        json!({"canvasId":"doc","sessionId":sid}),
    )
    .await;
    let history = format!("{base}/history?canvasId=doc&sessionId={sid}");
    deny(a, &other, Method::GET, &history, Value::Null).await;
    let turn = turn(a, t, "read").await;
    let chat = json!({"turnId":turn.rsplit('/').next().unwrap(),"sessionId":sid,"canvasId":"doc","requestId":"chat-1",
        "modelKey":MODEL,"selectedNodeIds":["src"],"message":"读取当前画布","permissionMode":"read-only"});
    let mut bad = chat.clone();
    bad["references"] = json!([{"kind":"asset","id":"foreign"}]);
    deny(a, t, Method::POST, &format!("{base}/chat"), bad).await;
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("{base}/chat"))
        .header("authorization", format!("Bearer {t}"))
        .header("content-type", "application/json")
        .body(Body::from(chat.to_string()))
        .unwrap();
    let resp = a.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.into_body().into_data_stream();
    let mut confirmed = 0;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let data = stream.next().await.unwrap().unwrap();
            let v: Value = serde_json::from_slice(&data).unwrap();
            if v["type"] == "team_model_quote" && !v["quote"].is_null() {
                assert_eq!(f.seen.lock().unwrap().len(), confirmed);
                assert_eq!(
                    get(a, t, &history).await["active"]["teamModelQuote"],
                    v["quote"]
                );
                let mut q = v["quote"].clone();
                q["canvasId"] = json!("doc");
                q["accepted"] = json!(true);
                let mut tampered = q.clone();
                tampered["points"] = json!(0);
                deny(
                    a,
                    t,
                    Method::POST,
                    &format!("{base}/chat/confirm"),
                    tampered,
                )
                .await;
                post_ok(a, t, &format!("{base}/chat/confirm"), q).await;
                confirmed += 1;
            }
            if v["type"] == "turn_end" {
                assert_eq!(v["reply"], "已读取画布。", "{v}");
                assert!(v["error"].is_null());
                break;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(confirmed, 2);
    let reply = get(a, t, &history).await;
    assert_eq!(reply["turns"][0]["toolCalls"][0]["tool"], "canvas.get");
    assert_eq!(
        get(a, t, "/api/team/points").await["account"]["balance"],
        94
    );
    {
        let calls = f.seen.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["tools"].as_array().unwrap().len(), 2);
        assert!(!calls[1].to_string().contains("test-do-not-share"));
        assert!(calls[1].to_string().contains("窗外在下雨"));
    }
    let sid2 = field(
        &post_ok(a, t, &sessions, json!({"canvasId":"doc"})).await,
        "sessionId",
    );
    post_ok(
        a,
        t,
        &format!("{sessions}/activate"),
        json!({"canvasId":"doc","sessionId":sid}),
    )
    .await;
    let res = ok(
        a,
        t,
        Method::DELETE,
        &format!("{sessions}?canvasId=doc&sessionId={sid}"),
        Value::Null,
    )
    .await;
    assert_eq!(res["currentSessionId"], sid2);
    deny(a, t, Method::GET, &history, Value::Null).await;
}

#[tokio::test]
async fn disconnected_chat_can_reject_or_cancel_pending_quote_without_charging() {
    let f = fixture().await;
    let (a, t) = (&f.app, &f.token);
    let session = post_ok(
        a,
        t,
        "/api/team/assistant/sessions",
        json!({"canvasId":"doc"}),
    )
    .await;
    let sid = field(&session, "sessionId");
    let history = format!("/api/team/assistant/history?canvasId=doc&sessionId={sid}");
    for i in 0..2 {
        let current = turn(a, t, "read").await;
        let body = json!({"turnId":current.rsplit('/').next().unwrap(),"sessionId":sid,"requestId":format!("req-{i}"),"message":"观察","modelKey":MODEL,"permissionMode":"read-only","canvasId":"doc"});
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/team/assistant/chat")
            .header("authorization", format!("Bearer {t}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = a.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        drop(res);
        let mut quote = get(a, t, &history).await["active"]["teamModelQuote"].clone();
        quote["accepted"] = json!(false);
        quote["canvasId"] = json!("doc");
        if i == 0 {
            post_ok(a, t, "/api/team/assistant/chat/confirm", quote.clone()).await;
        } else {
            let result = post_ok(
                a,
                t,
                "/api/team/assistant/cancel",
                json!({"canvasId":"doc","sessionId":sid,"requestId":body["requestId"]}),
            )
            .await;
            assert_eq!(result["state"], "stopped");
        }
        quote["accepted"] = json!(true);
        deny(
            a,
            t,
            Method::POST,
            "/api/team/assistant/chat/confirm",
            quote,
        )
        .await;
    }
    let result = get(a, t, &history).await;
    assert_eq!(result["turns"].as_array().unwrap().len(), 2);
    assert!(
        result["turns"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["cancelled"] == true)
    );
    assert!(result["active"].is_null());
    assert_eq!(
        get(a, t, "/api/team/points").await["account"]["balance"],
        100
    );
    assert!(f.seen.lock().unwrap().is_empty());
    let ambiguous = Request::builder()
        .method(Method::POST)
        .uri("/api/team/assistant/turns")
        .header("authorization", format!("Bearer {t}"))
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"canvasId":"doc","permission":"read","permission":"edit"}"#,
        ))
        .unwrap();
    assert_eq!(
        a.clone().oneshot(ambiguous).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}
