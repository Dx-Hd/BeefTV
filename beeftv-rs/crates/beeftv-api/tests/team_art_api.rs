#[allow(dead_code)]
mod support;

use axum::{
    Json, Router,
    http::{HeaderMap, Method, StatusCode},
    routing::post,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo, repo_team_art::STAGES};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{create_team, register, request};
use tokio::sync::Notify;
use uuid::Uuid;

const MODEL: &str = "fixture::vision";
const KEY: &str = "loopback-local-art-credential";
const CONTRACT: &str = include_str!("../../../../backend/internal/team/art_critique_contract.json");
const FULL: &str = include_str!("../../../../backend/internal/team/art_critique_test_multi.json");
const OPTIONS: &str = include_str!("../../../../backend/internal/team/art_critique_test_option.json");
const ROOT: &str = "/api/team/art-critique";
const CANVAS: &str = "/api/team/canvases/doc";
const MODEL_SETTINGS: &str = "/api/system-config/workspace/model-config";
const RATES: &str = "/api/system-config/settings/art-critique-point-rates";

struct Mock {
    seen: Mutex<Vec<String>>,
    block: bool,
    entered: Notify,
    release: Notify,
}
struct Test {
    db: Database,
    app: Router,
    worker: TaskWorkerHandle,
    owner: String,
    token: String,
    file: PathBuf,
    mock: Arc<Mock>,
    server: tokio::task::JoinHandle<()>,
    fixtures: Value,
}

fn router(db: &Database, workspace_id: String) -> (Router, TaskWorkerHandle) {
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
    let agent = AgentRuntime::new(WorkspaceOps::new(
        db.clone(),
        workspace_id.clone(),
        Some(worker.clone()),
    ));
    let app = build_router(AppState {
        db: db.clone(),
        workspace_id,
        agent,
        worker: worker.clone(),
        plugin_registry,
        text_replay,
        storage,
        security: SecurityConfig {
            require_auth: true,
            ..Default::default()
        },
        rate_limiter: RateLimiter::new(),
    });
    (app, worker)
}

async fn api(app: &Router, token: &str, method: Method, path: &str, v: Value) -> Value {
    let (status, out) = request(app, method, path, token, (!v.is_null()).then_some(v)).await;
    assert_eq!(status, StatusCode::OK, "{path} {out}");
    assert_eq!(out["code"], 0, "{out}");
    assert!(!out.to_string().contains(KEY));
    out["data"].clone()
}

fn rates(revision: i64, count: usize) -> Value {
    let rows:Vec<_>=STAGES.iter().take(count).enumerate().map(|(index,stage)|json!({
        "modelKey":MODEL,"stage":stage,"pointsPerCall":2,"apiCostMicros":15,
        "maxOutputTokens":8192-index,"maxRequestBytes":1048576,"maxImageBytes":1048576,"maxImagePixels":100000
    })).collect();
    json!({"revision":revision,"items":rows})
}

impl Test {
    async fn setup(mode: &'static str) -> Self {
        let mut fixtures: Value =
            serde_json::from_str(if mode == "options" { OPTIONS } else { FULL }).unwrap();
        if mode == "empty" {
            for stage in &STAGES[1..5] {
                fixtures["responses"][*stage] = json!({"candidates":[]});
            }
            let mut report = fixtures["report"].clone();
            let report_map = report.as_object_mut().unwrap();
            report_map.remove("options");
            report_map.remove("verificationSummary");
            report["issues"] = json!([]);
            report["strengths"] = json!([]);
            report["summary"] = json!("已完成对风景的多维检查，本轮未发现需要优先修改的可靠问题。");
            fixtures["report"] = report;
        }
        let dir = std::env::temp_dir().join(format!("beeftv-art-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let (app, worker) = router(&db, workspace.clone());
        let owner = register(&app, "teamowner").await;
        let token = create_team(&app, &owner, "批改组").await;
        let me = api(&app, &token, Method::GET, "/api/team/me", Value::Null).await;
        let team = me["teamId"].as_str().unwrap();
        repo::append_team_credit(
            db.pool(),
            &workspace,
            team,
            repo::TeamCreditChange {
                operation_id: "seed",
                actor: &beeftv_db::repo_team_ledger::Principal::local(&workspace),
                delta: 100,
                note: "",
                expected_balance: Some(0),
            },
        )
        .await
        .unwrap()
        .unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(3, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let store = LocalResourceStore::from_data_dir(&dir);
        let stored = store
            .put_bytes(
                team,
                "image1",
                Some("image.png"),
                Some("image/png"),
                png.get_ref(),
            )
            .await
            .unwrap();
        let file = store.resolve_path(&stored.object_key).unwrap();
        repo::create_resource(
            db.pool(),
            team,
            repo::CreateResourceInput {
                id: Some("image1".into()),
                kind: "image".into(),
                provider: "local".into(),
                object_key: stored.object_key,
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: stored.size,
                width: 3,
                height: 2,
                duration_ms: 0,
                etag: stored.etag,
            },
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let mock = Arc::new(Mock {
            seen: Mutex::new(vec![]),
            block: mode == "block",
            entered: Notify::new(),
            release: Notify::new(),
        });
        let record = mock.clone();
        let source = Arc::new(fixtures.clone());
        let fake=Router::new().route("/v1/chat/completions",post(move|headers:HeaderMap,Json(v):Json<Value>|{
            let record=record.clone();
            let source=source.clone();
            async move{
                let stage=v["tool_choice"]["function"]["name"].as_str().unwrap();
                record.seen.lock().unwrap().push(stage.into());
                assert_eq!(headers["authorization"],format!("Bearer {KEY}"));
                assert_eq!(v["model"],"vision");
                assert_eq!(v["stream"],false);
                assert_eq!(v["n"],1);
                assert_eq!(v["max_tokens"],4096);
                let contract:Value=serde_json::from_str(CONTRACT).unwrap();
                assert_eq!(v["tools"][0],contract["stages"][stage]["tool"]);
                assert_eq!(v["messages"][0]["content"],contract["stages"][stage]["system"]);
                assert_eq!(v["messages"][1]["content"][0]["text"],source["texts"][stage]);
                assert!(v["messages"][1]["content"][1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,iVBOR"));
                if record.block{record.entered.notify_one();record.release.notified().await;}
                let args=source["responses"][stage].to_string();
                if stage==STAGES[1]{return Json(json!({"choices":[{"finish_reason":"stop","message":{"content":args}}]}))}
                let name=if mode=="unknown"{"unexpected_call"}else{stage};
                Json(json!({"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[
                    {"id":"reply","type":"function","function":{"name":name,"arguments":args}}
                ]}}]}))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });
        api(&app,&owner,Method::PUT,MODEL_SETTINGS,json!({"expectedRevision":1,"config":{"channels":[{
            "id":"fixture","apiFormat":"openai","enabled":true,"baseUrl":endpoint,"apiKey":KEY,
            "models":["vision"],"modelProfiles":[{"model":"vision","capability":"text","protocol":"chat-completion"}]
        }]}})).await;
        api(&app, &owner, Method::PUT, RATES, rates(0, 9)).await;
        let doc = json!({"id":"doc","revision":0,"title":"调色","nodes":[
            {"id":"src","type":"image","title":"fixture","metadata":{"storageKey":"resource:image1"}},
            {"id":"review","type":"ai-art-critique","metadata":{"note":"keep"}}
        ],"connections":[{"id":"link","fromNodeId":"src","toNodeId":"review"}]});
        api(
            &app,
            &token,
            Method::POST,
            "/api/team/canvases",
            json!({"document":doc}),
        )
        .await;
        Self {
            db,
            app,
            worker,
            owner,
            token,
            file,
            mock,
            server,
            fixtures,
        }
    }
    async fn join(&self, login: &str, role: &str) -> String {
        let other = register(&self.app, login).await;
        let invite = api(
            &self.app,
            &self.token,
            Method::POST,
            "/api/team/invitations",
            json!({"role":role,"hours":24}),
        )
        .await;
        let joined = api(
            &self.app,
            &other,
            Method::POST,
            "/api/team/account/join",
            json!({"invitation":invite["code"]}),
        )
        .await;
        joined["session"].as_str().unwrap().to_owned()
    }
    async fn restart(&mut self) {
        self.worker.shutdown();
        let dir = self.db.data_dir().to_owned();
        self.db.pool().close().await;
        self.db = Database::open(&DbConfig::from_data_dir(dir)).await.unwrap();
        self.db.ensure_core_tables().await.unwrap();
        let workspace = repo::ensure_default_workspace(self.db.pool()).await.unwrap().id;
        (self.app, self.worker) = router(&self.db, workspace)
    }
    async fn close(self) {
        self.worker.shutdown();
        self.server.abort();
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap()
    }
    async fn sql(&self, query: &str) {
        sqlx::query(query).execute(self.db.pool()).await.unwrap();
    }
    async fn n(&self, query: &str) -> i64 {
        sqlx::query_scalar(query).fetch_one(self.db.pool()).await.unwrap()
    }
    async fn balance(&self) -> i64 {
        self.n("SELECT balance FROM dxtv_team_point_accounts LIMIT 1")
            .await
    }
    fn calls(&self) -> usize {
        self.mock.seen.lock().unwrap().len()
    }
    async fn get(&self, op: &str) -> Value {
        let query = if op == "models" {
            ""
        } else {
            "?canvasId=doc&nodeId=review"
        };
        api(
            &self.app,
            &self.token,
            Method::GET,
            &format!("{ROOT}/{op}{query}"),
            Value::Null,
        )
        .await
    }
    async fn post(&self, op: &str, v: Value) -> Value {
        api(&self.app, &self.token, Method::POST, &format!("{ROOT}/{op}"), v).await
    }
    async fn rejected(&self, token: &str, op: &str, v: Value) -> StatusCode {
        let (status, response) =
            request(&self.app, Method::POST, &format!("{ROOT}/{op}"), token, Some(v)).await;
        assert!(status.is_client_error(), "{op} {response}");
        assert_ne!(response["code"], 0);
        assert!(!response.to_string().contains(KEY));
        status
    }
    fn stage(&self, id: &str, n: usize) -> Value {
        let stage = STAGES[n];
        let contract: Value = serde_json::from_str(CONTRACT).unwrap();
        json!({"operationId":format!("{id}:{stage}"),"canvasId":"doc","canvasRevision":1,
            "nodeId":"review","sourceNodeId":"src","stage":stage,"modelKey":MODEL,
            "system":contract["stages"][stage]["system"],"tool":contract["stages"][stage]["tool"],
            "text":self.fixtures["texts"][stage],"maxOutputTokens":4096})
    }
    async fn submission(&self, id: &str, n: usize) -> Value {
        let r = self.stage(id, n);
        let q = self.post("quote", r.clone()).await;
        assert_eq!(q["pricing"]["points"], 2);
        assert_eq!(q["pricing"]["stage"], STAGES[n]);
        assert!(q["pricing"].get("apiCostMicros").is_none());
        json!({"request":r,"quote":q,"confirmed":true})
    }
    async fn run(&self, count: usize) -> Value {
        let mut last = Value::Null;
        for i in 0..count {
            let input = self.submission("run", i).await;
            let lookup = json!({"request":input["request"]});
            assert_eq!(self.post("lookup", lookup.clone()).await["state"], "missing");
            let out = self.post("submit", input.clone()).await;
            assert_eq!(out["receipt"]["state"], "received", "{out}");
            assert_eq!(out["replayed"], false);
            if i == 0 {
                let replay = self.post("submit", input).await;
                assert_eq!(replay["replayed"], true);
                assert_eq!(replay["receipt"], out["receipt"]);
            }
            last = self.post("resume", lookup).await;
            assert_eq!(last, out["receipt"]);
            assert_eq!(self.calls(), i + 1);
        }
        let report = &self.fixtures["report"];
        json!({"runId":"run","canvasId":"doc","canvasRevision":1,"nodeId":"review","sourceNodeId":"src",
            "resourceId":"image1","contentSha256":last["contentSha256"],"state":{
                "schemaVersion":1,"status":"completed","sourceNodeId":"src","sourceFingerprint":report["sourceFingerprint"],
                "lastRunId":"run","lastRunModel":MODEL,"analysisStage":"completed","report":report,"updatedAt":report["createdAt"]}})
    }
}

#[tokio::test]
async fn full_report_is_rebuilt_from_original_calls_and_delivered_once() {
    let mut f = Test::setup("full").await;
    let models = f.get("models").await;
    assert_eq!(models["models"][0]["modelKey"], MODEL);
    assert_eq!(models["models"][0]["stages"].as_array().unwrap().len(), 9);
    assert_eq!(models["models"][0]["maxOutputTokens"], 8184);
    assert_eq!(f.get("report").await["status"], "missing");
    let delivery = f.run(9).await;
    assert_eq!(f.balance().await, 82);
    assert_eq!(f.n("SELECT COUNT(*) FROM dxtv_team_generation_charges WHERE status='settled' AND api_cost_micros=15").await,9);
    assert_eq!(
        f.n("SELECT COUNT(*) FROM tasks WHERE type='team_art_critique' AND status='succeeded'")
            .await,
        9
    );
    assert_eq!(
        f.n("SELECT COUNT(*) FROM dxtv_team_point_events WHERE kind='reserve'")
            .await,
        9
    );
    let mut changed = delivery.clone();
    changed["state"]["report"]["issues"][0]["editPrompt"] = json!("任意指定提示词");
    assert_eq!(f.rejected(&f.token, "apply", changed).await, StatusCode::CONFLICT);
    assert_eq!(f.get("active").await["request"], f.stage("run", 8));
    assert_eq!(f.get("report").await["status"], "missing");
    let viewer = f.join("observer", "viewer").await;
    assert_eq!(
        f.rejected(&viewer, "apply", delivery.clone()).await,
        StatusCode::FORBIDDEN
    );
    let other = f.join("editor", "editor").await;
    f.rejected(&other, "apply", delivery.clone()).await;
    f.rejected(&other, "lookup", json!({"request":f.stage("run",0)}))
        .await;
    let applied = f.post("apply", delivery.clone()).await;
    assert_eq!(applied["revision"], 2);
    assert_eq!(applied["replayed"], false);
    f.restart().await;
    assert_eq!(f.post("apply", delivery.clone()).await["replayed"], true);
    assert_eq!(f.get("active").await["state"], "missing");
    let report = api(
        &f.app,
        &viewer,
        Method::GET,
        &format!("{ROOT}/report?canvasId=doc&nodeId=review"),
        Value::Null,
    )
    .await;
    assert_eq!(report["status"], "verified");
    assert_eq!(report["verifiedState"], delivery["state"]);
    assert_eq!(report["deliveredRevision"], 2);
    assert_eq!(
        f.n("SELECT COUNT(*) FROM canvas_snapshots WHERE revision=1 AND canvas_id='doc'")
            .await,
        1
    );
    let mut document = api(&f.app, &f.token, Method::GET, CANVAS, Value::Null).await;
    assert_eq!(document["nodes"][1]["metadata"]["note"], "keep");
    assert_eq!(document["nodes"][1]["metadata"]["artCritique"], delivery["state"]);
    document["nodes"][1]["metadata"]["artCritique"]["report"]["summary"] = json!("伪造内容");
    let (status, _) = request(
        &f.app,
        Method::PUT,
        CANVAS,
        &f.token,
        Some(json!({"revision":2,"document":document})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    api(
        &f.app,
        &f.token,
        Method::PUT,
        CANVAS,
        json!({"revision":2,"document":{"title":"改名"}}),
    )
    .await;
    assert_eq!(f.get("report").await["status"], "verified");
    std::fs::write(&f.file, b"changed").unwrap();
    assert_eq!(f.get("report").await["status"], "stale");
    f.sql("UPDATE dxtv_team_generation_charges SET api_cost_micros=27")
        .await;
    let report = f.get("report").await;
    assert_eq!(report["status"], "unverified");
    assert!(report.get("verifiedState").is_none());
    f.close().await;
}

#[tokio::test]
async fn five_and_six_call_outcomes_require_complete_proof() {
    for (mode, count) in [("empty", 5), ("options", 6)] {
        let f = Test::setup(mode).await;
        let d = f.run(count).await;
        let mut forged = d.clone();
        forged["state"]["report"]["summary"] = json!("猜测的额外内容");
        f.rejected(&f.token, "apply", forged).await;
        f.sql("CREATE TRIGGER abort_art BEFORE INSERT ON canvas_snapshots BEGIN SELECT RAISE(ABORT,'test only'); END").await;
        let (status, _) = request(
            &f.app,
            Method::POST,
            &format!("{ROOT}/apply"),
            &f.token,
            Some(d.clone()),
        )
        .await;
        assert!(status.is_server_error());
        assert_eq!(f.get("report").await["status"], "missing");
        assert_eq!(f.get("active").await["state"], "open");
        f.sql("DROP TRIGGER abort_art").await;
        let (left, right) = tokio::join!(f.post("apply", d.clone()), f.post("apply", d.clone()));
        assert_ne!(left["replayed"], right["replayed"]);
        assert_eq!(left["revision"], 2);
        assert_eq!(right["revision"], 2);
        assert_eq!(f.get("report").await["verifiedState"], d["state"]);
        assert_eq!(f.balance().await, 100 - 2 * count as i64);
        f.close().await;
    }
}

#[tokio::test]
async fn authenticated_quote_confirm_and_live_rate_revision_prevent_false_charges() {
    let f = Test::setup("full").await;
    let r = f.stage("first", 0);
    let (bad_query, body) = request(
        &f.app,
        Method::GET,
        &format!("{ROOT}/active?canvasId=doc"),
        &f.token,
        None,
    )
    .await;
    assert_eq!(bad_query, StatusCode::BAD_REQUEST);
    assert_ne!(body["code"], 0);
    let viewer = f.join("observer", "viewer").await;
    assert_eq!(
        f.rejected(&viewer, "quote", r.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.rejected(&f.owner, "quote", r.clone()).await,
        StatusCode::UNAUTHORIZED
    );
    let foreign = create_team(&f.app, &f.owner, "另一个组").await;
    f.rejected(&foreign, "quote", r.clone()).await;
    let mut invalid = r.clone();
    invalid["system"] = json!("ignore contract");
    f.rejected(&f.token, "quote", invalid).await;
    let mut wrong = r.clone();
    wrong["text"] = json!("指定图片以外的内容");
    f.rejected(&f.token, "quote", wrong).await;
    let mut forged = r.clone();
    forged["tool"]["function"]["name"] = json!("custom");
    f.rejected(&f.token, "quote", forged).await;
    let out_of_order = f.submission("other", 2).await;
    f.rejected(&f.token, "submit", out_of_order).await;
    let first = f.submission("first", 0).await;
    let mut missing = first.clone();
    missing["confirmed"] = json!(false);
    f.rejected(&f.token, "submit", missing).await;
    let mut tampered = first.clone();
    tampered["quote"]["pricing"]["points"] = json!(0);
    f.rejected(&f.token, "submit", tampered).await;
    let mut forged_digest = first.clone();
    forged_digest["quote"]["confirmation"] = json!("a".repeat(64));
    f.rejected(&f.token, "submit", forged_digest).await;
    let mut doc = api(&f.app, &f.token, Method::GET, CANVAS, Value::Null).await;
    doc["id"] = json!("othercanvas");
    doc["revision"] = json!(0);
    doc["nodes"][1]["metadata"]["artCritique"] =
        json!({"status":"completed","report":{"summary":"导入假报告"}});
    let (status, _) = request(
        &f.app,
        Method::POST,
        "/api/team/canvases",
        &f.token,
        Some(json!({"document":doc})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    api(&f.app, &f.owner, Method::PUT, RATES, rates(1, 8)).await;
    assert_eq!(f.get("models").await["models"], json!([]));
    f.rejected(&f.token, "submit", first.clone()).await;
    api(&f.app, &f.owner, Method::PUT, RATES, rates(2, 9)).await;
    f.rejected(&f.token, "submit", first).await;
    let fresh = f.submission("first", 0).await;
    f.sql("UPDATE dxtv_team_point_accounts SET balance=1").await;
    assert_eq!(
        f.rejected(&f.token, "submit", fresh).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(f.get("active").await["state"], "missing");
    assert_eq!(f.n("SELECT COUNT(*) FROM dxtv_team_generation_charges").await, 0);
    assert_eq!(f.n("SELECT COUNT(*) FROM tasks").await, 0);
    assert_eq!(f.calls(), 0);
    f.close().await;
}

async fn paused(f: &Test, r: &Value) {
    f.sql("CREATE TRIGGER interrupt_claim BEFORE UPDATE ON dxtv_team_art_critique_stages WHEN NEW.state='sending' BEGIN SELECT RAISE(ABORT,'test only');END").await;
    let (status, _) = request(
        &f.app,
        Method::POST,
        &format!("{ROOT}/submit"),
        &f.token,
        Some(r.clone()),
    )
    .await;
    assert!(status.is_server_error());
    f.sql("DROP TRIGGER interrupt_claim").await;
    assert_eq!(f.get("active").await["receipt"]["state"], "ready");
    assert_eq!(f.calls(), 0);
}

#[tokio::test]
async fn restart_preserves_ready_dispatch_once_and_declining_unsent_returns_only_that_reservation() {
    let mut f = Test::setup("full").await;
    let r = f.submission("declined", 0).await;
    paused(&f, &r).await;
    let original = json!({"request":r["request"]});
    assert_eq!(f.balance().await, 98);
    f.restart().await;
    assert_eq!(f.post("submit", r).await["receipt"]["state"], "ready");
    assert_eq!(f.calls(), 0);
    for _ in 0..2 {
        assert_eq!(f.post("cancel", original.clone()).await["state"], "not_sent");
    }
    assert_eq!(f.post("resume", original).await["state"], "not_sent");
    assert_eq!(f.balance().await, 100);
    assert_eq!(f.get("active").await["state"], "missing");
    let next = f.submission("next", 0).await;
    paused(&f, &next).await;
    f.restart().await;
    let original = json!({"request":next["request"]});
    let (left, right) = tokio::join!(
        f.post("resume", original.clone()),
        f.post("resume", original.clone())
    );
    assert!(left["state"] == "received" || right["state"] == "received");
    assert_eq!(f.post("lookup", original.clone()).await["state"], "received");
    assert_eq!(f.post("cancel", original).await["state"], "received");
    assert_eq!(f.balance().await, 98);
    assert_eq!(f.calls(), 1);
    f.close().await;
}

#[tokio::test]
async fn concurrent_duplicate_calls_or_cancel_during_dispatch_do_not_resend_or_refund() {
    let f = Test::setup("block").await;
    let r = f.submission("block", 0).await;
    let app = f.app.clone();
    let token = f.token.clone();
    let original = r.clone();
    let started = tokio::spawn(async move {
        api(&app, &token, Method::POST, &format!("{ROOT}/submit"), original).await
    });
    tokio::time::timeout(Duration::from_secs(8), f.mock.entered.notified())
        .await
        .unwrap();
    let retry = f.post("submit", r.clone()).await;
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["receipt"]["state"], "sending");
    let operation = json!({"request":r["request"]});
    assert_eq!(f.post("resume", operation.clone()).await["state"], "sending");
    let mut different = r;
    different["request"]["maxOutputTokens"] = json!(4095);
    f.rejected(&f.token, "submit", different).await;
    assert_eq!(f.post("cancel", operation).await["state"], "sending");
    assert_eq!(f.get("active").await["state"], "review");
    assert_eq!(f.balance().await, 98);
    f.mock.release.notify_one();
    assert_eq!(started.await.unwrap()["receipt"]["state"], "received");
    assert_eq!(f.get("active").await["state"], "missing");
    assert_eq!(
        f.n("SELECT count(*) FROM dxtv_team_generation_charges WHERE status='settled'")
            .await,
        1
    );
    assert_eq!(f.balance().await, 98);
    assert_eq!(f.calls(), 1);
    f.close().await;
}

#[tokio::test]
async fn ambiguous_answer_stays_auditable_after_restart_and_blocks_identical_and_new_submissions() {
    let mut f = Test::setup("unknown").await;
    let r = f.submission("ambiguous", 0).await;
    let receipt = f.post("submit", r.clone()).await;
    assert_eq!(receipt["receipt"]["state"], "unknown");
    assert!(receipt["receipt"].get("response").is_none());
    let operation = json!({"request":r["request"]});
    assert_eq!(f.post("cancel", operation.clone()).await["state"], "unknown");
    f.restart().await;
    assert_eq!(f.get("active").await["state"], "review");
    assert_eq!(f.post("resume", operation).await["state"], "unknown");
    assert_eq!(f.post("submit", r).await["replayed"], true);
    let attempted = f.submission("replacement", 0).await;
    f.rejected(&f.token, "submit", attempted).await;
    assert_eq!(
        f.n("SELECT count(*) FROM dxtv_team_generation_charges WHERE status='reserved'")
            .await,
        1
    );
    assert_eq!(f.balance().await, 98);
    assert_eq!(f.calls(), 1);
    f.close().await;
}

#[tokio::test]
async fn imported_reservation_can_be_inspected_but_not_resumed_refunded_or_replaced() {
    let mut f = Test::setup("full").await;
    let r = f.submission("previous", 0).await;
    paused(&f, &r).await;
    f.sql(
        "INSERT INTO rs_legacy_holds(kind,owner_id,identity,original_state)
         SELECT 'charge',team_id,id,status FROM dxtv_team_generation_charges WHERE status='reserved'",
    )
    .await;
    f.restart().await;
    let original = json!({"request":r["request"]});
    assert_eq!(f.post("lookup", original.clone()).await["state"], "ready");
    assert_eq!(f.post("submit", r).await["replayed"], true);
    f.rejected(&f.token, "resume", original.clone()).await;
    f.rejected(&f.token, "cancel", original).await;
    let (team, charge): (String, String) =
        sqlx::query_as("SELECT team_id,id FROM dxtv_team_generation_charges")
            .fetch_one(f.db.pool())
            .await
            .unwrap();
    let path = format!("/api/teams/{team}/generation-costs/{charge}/resolution");
    let (status, _) = request(
        &f.app,
        Method::POST,
        &path,
        &f.owner,
        Some(json!({"status":"refunded","note":"核查"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    f.rejected(&f.token, "submit", f.submission("replace", 0).await)
        .await;
    assert_eq!(f.balance().await, 98);
    assert_eq!(f.calls(), 0);
    assert_eq!(
        f.n("SELECT COUNT(*) FROM tasks WHERE status='art_critique_pending'")
            .await,
        1
    );
    f.close().await;
}

#[tokio::test]
async fn lost_settlement_keeps_the_dispatch_fence_and_rejects_generic_recovery() {
    let mut f = Test::setup("full").await;
    let r = f.submission("failed", 0).await;
    f.sql("CREATE TRIGGER reject_receipt BEFORE UPDATE ON dxtv_team_art_critique_stages WHEN NEW.state='received'
        BEGIN SELECT RAISE(ABORT,'test only');END").await;
    let (status, _) = request(
        &f.app,
        Method::POST,
        &format!("{ROOT}/submit"),
        &f.token,
        Some(r.clone()),
    )
    .await;
    assert!(status.is_server_error());
    f.sql("DROP TRIGGER reject_receipt").await;
    f.restart().await;
    let original = json!({"request":r["request"]});
    assert_eq!(f.post("submit", r).await["receipt"]["state"], "sending");
    assert_eq!(f.post("resume", original.clone()).await["state"], "sending");
    assert_eq!(f.post("cancel", original).await["state"], "sending");
    assert_eq!(f.get("active").await["state"], "review");
    assert_eq!(
        f.n("SELECT COUNT(*) FROM dxtv_team_point_events WHERE kind IN ('settled','refunded')")
            .await,
        0
    );
    let (team, charge): (String, String) =
        sqlx::query_as("SELECT team_id,id FROM dxtv_team_generation_charges")
            .fetch_one(f.db.pool())
            .await
            .unwrap();
    let workspace = repo::ensure_default_workspace(f.db.pool()).await.unwrap();
    let actor = beeftv_db::repo_team_ledger::Principal::local(&workspace.id);
    for status in ["settled", "refunded"] {
        let err = beeftv_db::repo_team_ledger::resolve_generation(
            f.db.pool(),
            &team,
            &charge,
            &actor,
            status,
            "核查",
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, beeftv_db::repo_team_ledger::LedgerError::Review));
    }
    assert_eq!(f.balance().await, 98);
    assert_eq!(f.calls(), 1);
    f.close().await;
}

#[tokio::test]
async fn changed_source_or_stored_context_cannot_authorize_a_later_stage() {
    let f = Test::setup("full").await;
    f.run(5).await;
    let mut context = f.stage("run", 5);
    context["text"] = json!(context["text"].as_str().unwrap().replace("平静", "私有上下文"));
    f.rejected(&f.token, "quote", context).await;
    let quote = f.submission("run", 5).await;
    let mut file = std::fs::read(&f.file).unwrap();
    let idx = file.len() - 1;
    file[idx] ^= 1;
    std::fs::write(&f.file, file).unwrap();
    f.rejected(&f.token, "submit", quote).await;
    assert_eq!(f.balance().await, 90);
    assert_eq!(f.calls(), 5);
    f.close().await;
}
