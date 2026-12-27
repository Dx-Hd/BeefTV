#[path = "team_workflow_api/legacy.rs"]
mod legacy;
#[path = "team_workflow_api/media.rs"]
mod media;
#[path = "support/fixtures.rs"]
mod samples;
#[path = "team_workflow_api/speech.rs"]
mod speech;
#[path = "team_workflow_api/status.rs"]
mod status;
#[allow(dead_code)]
mod support;
use axum::{
    Json, Router,
    http::{Method, StatusCode},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_core::{connection, model_config};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{create_team, register, request};
use uuid::Uuid;

struct Fixture {
    app: Router,
    db: Database,
    worker: TaskWorkerHandle,
    workspace: String,
    team: String,
    member: String,
    token: String,
    owner: String,
}

async fn router(db: &Database) -> (Router, TaskWorkerHandle, String) {
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
    let plugin_registry = PluginRegistry::with_builtins();
    assert!(plugin_registry.load_from_dir("../../../plugin-packages") > 0);
    assert!(!plugin_registry.get("openai-image").unwrap().manifest.builtin);
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        1,
    );
    let agent = AgentRuntime::new(WorkspaceOps::new(
        db.clone(),
        workspace.clone(),
        Some(worker.clone()),
    ));
    let app = build_router(AppState {
        db: db.clone(),
        workspace_id: workspace.clone(),
        text_replay,
        storage,
        plugin_registry,
        worker: worker.clone(),
        agent,
        security: SecurityConfig {
            require_auth: true,
            ..Default::default()
        },
        rate_limiter: RateLimiter::new(),
    });
    (app, worker, workspace)
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-team-workflow-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let (app, worker, workspace) = router(&db).await;
        let owner = register(&app, "teamowner").await;
        let token = create_team(&app, &owner, "分镜一组").await;
        let (status, me) = request(&app, Method::GET, "/api/team/me", &token, None).await;
        assert_eq!(status, StatusCode::OK, "{me}");
        let team = me["data"]["teamId"].as_str().unwrap().to_owned();
        let member = me["data"]["id"].as_str().unwrap().to_owned();
        repo::append_team_credit(
            db.pool(),
            &workspace,
            &team,
            repo::TeamCreditChange {
                operation_id: "fixture-credit",
                actor: &beeftv_db::repo_team_ledger::Principal::local(&workspace),
                delta: 100,
                note: "test",
                expected_balance: Some(0),
            },
        )
        .await
        .unwrap()
        .unwrap();
        Self {
            app,
            db,
            workspace,
            team,
            member,
            token,
            owner,
            worker,
        }
    }
    async fn restart(&mut self) {
        self.worker.shutdown();
        let path = self.db.data_dir().to_owned();
        self.db.pool().close().await;
        self.db = Database::open(&DbConfig::from_data_dir(&path)).await.unwrap();
        self.db.ensure_core_tables().await.unwrap();
        (self.app, self.worker, _) = router(&self.db).await;
    }
    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        request(
            &self.app,
            method,
            &format!("/api/team{path}"),
            &self.token,
            (!body.is_null()).then_some(body),
        )
        .await
    }
    async fn api(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, reply) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {reply}");
        assert_eq!(reply["code"], 0);
        reply["data"].clone()
    }
    async fn post(&self, path: &str, body: Value) -> Value {
        self.api(Method::POST, path, body).await
    }
    async fn get(&self, path: &str) -> Value {
        self.api(Method::GET, path, Value::Null).await
    }
    async fn balance(&self) -> i64 {
        repo::get_team(self.db.pool(), &self.workspace, &self.team)
            .await
            .unwrap()
            .unwrap()
            .credit_balance
    }
    async fn close(self) {
        self.worker.shutdown();
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap();
    }
    async fn create_canvas(&self, id: &str, doc: Value) {
        repo::create_canvas_project(
            self.db.pool(),
            &self.team,
            Some(id.to_owned()),
            "团队画布".into(),
            doc.to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
    }
    async fn workflow(&self) -> (String, Value) {
        let image = |id: &str, prompt: &str| {
            json!({"id":id,"operationId":"generate.image","operationVersion":1,"title":id,
            "role":"operation","mediaType":"image","config":{"modelOption":"studio::still","prompt":prompt,"quality":"high","size":"1024x1024"}})
        };
        let def = json!({"version":1,"nodes":[{"id":"input","title":"场景","role":"input","mediaType":"text"},
            image("second","第二镜"),image("first","开始 @[node:input]")],
            "edges":[{"fromNodeId":"first","fromPort":"output","toNodeId":"second","toPort":"referenceImages","order":0},
            {"fromNodeId":"input","fromPort":"output","toNodeId":"first","toPort":"prompt"}],"outputNodeIds":["second"]});
        // The saved response fills the omitted port order. The canvas still
        // has the definition supplied during creation.
        let mut normalized = def.clone();
        normalized["edges"][1]["order"] = json!(0);
        let template = repo::create_workflow_with_definition(
            self.db.pool(),
            &self.team,
            "连续分镜".into(),
            String::new(),
            normalized.to_string(),
        )
        .await
        .unwrap();
        let slot = |id: &str, kind: &str, role: &str| {
            json!({"id":format!("slot-{id}"),"parentId":"frame","type":kind,
            "metadata":{"workflowSlot":{"instanceId":"ctrl","role":role,"nodeId":id,"mediaType":kind}}})
        };
        let mut text = slot("input", "text", "input");
        text["metadata"]["content"] = json!("雨天");
        let doc = json!({"nodes":[{"id":"frame","type":"reusable-workflow"},
            {"id":"ctrl","type":"workflow-control","parentId":"frame","metadata":{"reusableWorkflow":{"templateId":template.id,"templateRevision":1,"definition":def}}},
            text,slot("first","image","operation"),slot("second","image","operation")],
            "connections":[{"fromNodeId":"slot-first","toNodeId":"slot-second"},{"fromNodeId":"slot-input","toNodeId":"slot-first"}]});
        self.create_canvas("story", doc).await;
        (
            format!("/canvas-workflows/{}/runs", template.id),
            json!({"canvasId":"story","canvasRevision":1,"templateRevision":1,"instanceId":"ctrl","clientOperationId":"workflow-run-001"}),
        )
    }
    async fn poll(&self, path: &str) -> Value {
        let mut response = Value::Null;
        for _ in 0..250 {
            response = self.get(path).await;
            if !matches!(
                response["status"].as_str(),
                Some("running" | "queued" | "checking")
            ) {
                return response;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        panic!("任务未结束 {path} {response}")
    }
}

#[tokio::test]
async fn workflow_start_is_atomic_scoped_and_durable() {
    let mut f = Fixture::new().await;
    let (path, body) = f.workflow().await;
    let (a, b) = tokio::join!(f.post(&path, body.clone()), f.post(&path, body.clone()));
    assert_eq!(a, b);
    assert_eq!(a["canvasRevision"], 2);
    assert_eq!(a["steps"][0]["nodeId"], "first");
    assert_eq!(a["status"], "waiting_confirmation");
    let id = a["id"].as_str().unwrap();
    let run = format!("/canvas-workflow-runs/{id}");
    let doc = f.get("/canvases/story").await;
    assert_eq!(doc["nodes"][3]["metadata"]["prompt"], "开始 雨天");
    let mut different = body.clone();
    different["canvasRevision"] = json!(2);
    assert_eq!(
        f.call(Method::POST, &path, different.clone()).await.0,
        StatusCode::CONFLICT
    );
    different["clientOperationId"] = json!("run-other");
    assert_eq!(
        f.call(Method::POST, &path, different).await.0,
        StatusCode::CONFLICT
    );
    f.restart().await;
    assert_eq!(
        f.get("/canvas-workflow-runs?canvasId=story&instanceId=ctrl")
            .await["run"],
        a
    );
    assert_eq!(f.get(&path).await["runs"][0], a);
    let other = create_team(&f.app, &f.owner, "分镜二组").await;
    assert_eq!(
        request(&f.app, Method::GET, &format!("/api/team{run}"), &other, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.call(
            Method::POST,
            &format!("{run}/next"),
            json!({"afterStepOperationId":"stale"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let cancelled = f.post(&format!("{run}/cancel"), json!({})).await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(f.post(&path, body).await, cancelled);
    assert_eq!(f.balance().await, 100);
    f.close().await;
}

fn confirmation(run: &Value, q: &Value) -> Value {
    json!({"canvasRevision":q["canvasRevision"],"configRevision":q["configRevision"],
        "rateRevision":q["pricing"]["rateRevision"],"points":q["pricing"]["points"],"stepOperationId":run["stepOperationId"]})
}

#[tokio::test]
async fn workflow_quotes_each_step_and_reuses_original_receipts() {
    let mut f = Fixture::new().await;
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let captures = calls.clone();
    let upstream=Router::new().fallback(move |uri:axum::http::Uri,data:axum::body::Bytes|{
        captures.lock().unwrap().push((uri.to_string(),String::from_utf8_lossy(&data).into_owned()));
        async move {Json(json!({"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}]}))}
    });
    let handle = tokio::spawn(async move { axum::serve(socket, upstream).await.unwrap() });
    configure_images(&f, &url).await;
    let (start, body) = f.workflow().await;
    let run = f.post(&start, body).await;
    let path = format!("/canvas-workflow-runs/{}", run["id"].as_str().unwrap());
    let quote = f.get(&format!("{path}/quote")).await;
    assert_eq!(quote["pricing"]["points"], 5);
    let confirmed = confirmation(&run, &quote);
    let mut bad = confirmed.clone();
    bad["points"] = json!(0);
    assert_eq!(
        f.call(Method::POST, &format!("{path}/confirm"), bad).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.balance().await, 100);
    let submit = format!("{path}/confirm");
    let (first, replay) = tokio::join!(f.post(&submit, confirmed.clone()), f.post(&submit, confirmed));
    assert_eq!(first["taskId"], replay["taskId"]);
    let loaded = f.poll(&path).await;
    assert_eq!(loaded["status"], "waiting_next", "{loaded}");
    assert_eq!(f.balance().await, 95);
    f.restart().await;
    let next_path = format!("{path}/next");
    let advance = json!({"afterStepOperationId":loaded["stepOperationId"]});
    let next = f.post(&next_path, advance.clone()).await;
    assert_eq!(next["stepIndex"], 1);
    assert_eq!(next["referenceNodeIds"], json!(["slot-first"]));
    assert_eq!(next["referenceResourceId"], loaded["steps"][0]["resourceId"]);
    assert_eq!(f.post(&next_path, advance).await, next);
    beeftv_domain::pricing::Kind::Image.save(&f.db,&f.member,&json!({"revision":1,"items":[{
        "modelKey":"studio::still","size":"1024x1024","quality":"high","pointsPerImage":9,"apiCostMicros":125,
        "allowReferenceImage":true
    }]})).await.unwrap();
    let q2 = f.get(&format!("{path}/quote")).await;
    assert_eq!(q2["pricing"]["referenceImages"], 1);
    assert_eq!(q2["pricing"]["points"], 9);
    let confirmed = confirmation(&next, &q2);
    f.post(&submit, confirmed.clone()).await;
    let done = f.poll(&path).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["outputs"][0]["nodeId"], "second");
    assert_eq!(done["outputs"][0]["resourceId"], done["steps"][1]["resourceId"]);
    assert_eq!(f.post(&submit, confirmed).await["chargeId"], done["chargeId"]);
    assert_eq!(f.balance().await, 86);
    let actual = calls.lock().unwrap().clone();
    assert_eq!(actual.len(), 2);
    assert_eq!(actual[0].0, "/v1/images/generations");
    let request: Value = serde_json::from_str(&actual[0].1).unwrap();
    assert_eq!(request["prompt"], "开始 雨天");
    assert_eq!(request["quality"], "high");
    assert_eq!(actual[1].0, "/v1/images/edits");
    assert!(
        actual[1].1.contains("第二镜")
            && actual[1].1.contains("name=\"image\"")
            && actual[1].1.contains("PNG")
            && actual[1].1.contains("high")
    );
    handle.abort();
    f.close().await;
}

async fn configure_images(f: &Fixture, url: &str) {
    model_config::save(
        &connection::system_dir(f.db.data_dir()),
        json!({"channels":[{
            "id":"studio","baseUrl":url,"enabled":true,"apiKey":"only-in-test","models":["still"],
            "modelProfiles":[{"model":"still","capability":"image","protocol":"openai-image"}]
        }]}),
        1,
    )
    .unwrap();
    beeftv_domain::pricing::Kind::Image.save(&f.db,&f.member,&json!({"revision":0,"items":[{
        "modelKey":"studio::still","size":"1024x1024","quality":"high","pointsPerImage":5,"apiCostMicros":125,
        "allowReferenceImage":true
    }]})).await.unwrap();
}

#[tokio::test]
async fn retry_quotes_a_new_attempt_while_recovery_downloads_only_the_existing_output() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let url = format!("{base}/generated");
    let submissions = Arc::new(AtomicUsize::new(0));
    let downloads = Arc::new(AtomicUsize::new(0));
    let (n, d) = (submissions.clone(), downloads.clone());
    let server = Router::new().fallback(move |uri: axum::http::Uri| {
        let reply = if uri.path() == "/generated" {
            if d.fetch_add(1, Ordering::SeqCst) == 0 {
                StatusCode::NOT_FOUND.into_response()
            } else {
                (
                    [("content-type", "image/png")],
                    media::png(),
                )
                    .into_response()
            }
        } else if n.fetch_add(1, Ordering::SeqCst) == 0 {
            Json(json!({"error":{"code":"failed","message":"fixture"}})).into_response()
        } else {
            Json(json!({"data":[{"url":url}]})).into_response()
        };
        async move { reply }
    });
    let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    configure_images(&f, &base).await;
    let (start, body) = f.workflow().await;
    let run = f.post(&start, body).await;
    let path = format!("/canvas-workflow-runs/{}", run["id"].as_str().unwrap());
    let submit = format!("{path}/confirm");
    let quote = format!("{path}/quote");
    f.post(&submit, confirmation(&run, &f.get(&quote).await)).await;
    let failed = f.poll(&path).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["canRetryStep"], true);
    assert_eq!(f.balance().await, 100);
    let retry = format!("{path}/retry-step");
    let parent = json!({"failedTaskId":failed["taskId"]});
    let pending = f.post(&retry, parent.clone()).await;
    assert_eq!(pending["status"], "waiting_confirmation");
    assert_ne!(pending["stepOperationId"], failed["stepOperationId"]);
    assert_eq!(f.post(&retry, parent).await, pending);
    assert_eq!(submissions.load(Ordering::SeqCst), 1);
    let submitted = f
        .post(&submit, confirmation(&pending, &f.get(&quote).await))
        .await;
    for _ in 0..100 {
        if f.get(&path).await["error"]
            .as_str()
            .is_some_and(|s| s.contains("取回"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(downloads.load(Ordering::SeqCst), 1);
    assert_eq!(f.balance().await, 95);
    f.restart().await;
    let resumed = f.post(&format!("{path}/recover-delivery"), json!({})).await;
    assert_eq!(resumed["taskId"], submitted["taskId"]);
    let result = f.poll(&path).await;
    assert_eq!(result["status"], "waiting_next", "{result}");
    assert_eq!(result["chargeId"], submitted["chargeId"]);
    assert_eq!(submissions.load(Ordering::SeqCst), 2);
    assert_eq!(downloads.load(Ordering::SeqCst), 2);
    assert_eq!(f.balance().await, 95);
    assert_eq!(
        f.post(&format!("{path}/cancel"), json!({})).await["status"],
        "cancelled"
    );
    handle.abort();
    f.close().await;
}

#[tokio::test]
async fn timeline_plan_is_semantic_scoped_and_read_only() {
    let f = Fixture::new().await;
    let path = "/timeline/render-plan";
    let mut req = json!({"timeline":{"version":2,"durationMs":5000,
        "tracks":[{"id":"v","muted":true},{"id":"a"},{"id":"s"},{"id":"hidden","visible":false}],
        "clips":[
            {"id":"later","kind":"image","trackId":"v","nodeId":"still","startMs":3000,"durationMs":1500},
            {"id":"first","kind":"video","trackId":"v","nodeId":"video","startMs":500,"durationMs":1500,
                "sourceStartMs":200,"directMedia":{"storageKey":"resource:private"}},
            {"id":"music","kind":"audio","trackId":"a","nodeId":"audio","durationMs":4000,"volume":0,"fadeOutMs":200},
            {"id":"words","kind":"subtitle","trackId":"s","startMs":1000,"durationMs":2000,"text":"   你好  "},
            {"id":"invisible","kind":"image","trackId":"hidden","nodeId":"unknown","durationMs":9000}],
        "output":{"width":720,"height":1280,"fps":24}},
        "sources":[{"id":"video","durationMs":1800},{"id":"audio","durationMs":4100},{"id":"still"}],"options":{"fps":60}});
    let plan = f.post(path, req.clone()).await;
    assert_eq!(plan["durationMs"], 5000);
    assert_eq!(plan["segments"].as_array().unwrap().len(), 5);
    assert_eq!(plan["segments"][0]["kind"], "gap");
    assert_eq!(plan["segments"][1]["hasAudio"], false);
    assert_eq!(plan["segments"][1]["sourceId"], "video");
    assert_eq!(plan["segments"][2]["durationMs"], 1000);
    assert_eq!(plan["audio"][0]["volume"], 0.0);
    assert_eq!(plan["audio"][0]["fadeOutMs"], 200);
    assert_eq!(plan["output"]["fps"], 60);
    assert_eq!(plan["output"]["width"], 720);
    assert_eq!(plan["subtitleSrt"], "1\n00:00:01,000 --> 00:00:03,000\n你好\n\n");
    assert!(!plan.to_string().contains("resource:private"));
    assert_eq!(
        request(
            &f.app,
            Method::POST,
            "/api/team/timeline/render-plan",
            "",
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    req["timeline"]["clips"][0]["startMs"] = json!(700);
    assert_eq!(f.call(Method::POST, path, req).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(f.balance().await, 100);
    assert!(
        repo::list_tasks(f.db.pool(), &f.team, None, false, 100)
            .await
            .unwrap()
            .is_empty()
    );
    f.close().await;
}
