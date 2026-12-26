#[path = "skill_market_api/hub.rs"]
mod hub;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo_skill_market as records, repo_skills};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use tower::ServiceExt;
use uuid::Uuid;

const OWNER: &str = "writer";

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        for _ in 0..10 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
}
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("skill-market-{}", Uuid::new_v4())))
    }
    async fn open(&self) -> Database {
        let db = Database::open(&DbConfig::from_data_dir(&self.0))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        db
    }
}

fn state(db: &Database, user: &str) -> AppState {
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
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), user.into(), None));
    AppState {
        db: db.clone(),
        workspace_id: user.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    }
}

struct Site {
    app: Router,
    ui: String,
}
impl Site {
    fn new(db: &Database, user: &str) -> Self {
        let s = state(db, user);
        let ui = s.agent.ui_sessions.issue(user).unwrap();
        Self {
            app: build_router(s),
            ui,
        }
    }
    async fn raw(
        &self,
        method: &str,
        path: &str,
        body: Value,
        ticket: &str,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/skills{path}"))
            .header(header::CONTENT_TYPE, "application/json");
        if !ticket.is_empty() {
            req = req.header("x-beeftv-ui-session", ticket);
        }
        let response = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let (head, body) = response.into_parts();
        let bytes = to_bytes(body, 8 << 20).await.unwrap();
        let raw = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(
            !raw.contains(hub::ACCESS) && !raw.contains(hub::DEVICE),
            "凭据不可返回浏览器"
        );
        let data = serde_json::from_str(&raw)
            .unwrap_or_else(|_| panic!("{method} {path} invalid response {}", head.status));
        (head.status, head.headers, data)
    }
    async fn call(&self, method: &str, path: &str, body: Value, expected: u16) -> Value {
        let (status, _, mut data) = self.raw(method, path, body, &self.ui).await;
        assert_eq!(status.as_u16(), expected, "{method} {path} {data}");
        assert_eq!(data["code"] == 0, status.is_success());
        if status.is_success() {
            data["data"].take()
        } else {
            data
        }
    }
    async fn get(&self, path: &str) -> Value {
        self.call("GET", path, Value::Null, 200).await
    }
    async fn post(&self, path: &str, body: Value) -> Value {
        self.call("POST", path, body, 200).await
    }
}

async fn control(base: &str, action: &str) -> Value {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    client
        .post(format!("{base}/control/{action}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn directory(site: &Site, base: &str) {
    let found = site
        .get("/market/search?q=market-demo&page=1&pageSize=20")
        .await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["items"][0]["skillId"], "market-demo");
    assert_eq!(found["items"][0]["compatibility"]["status"], "supported");
    let catalog = site.get("/market/catalog?q=market-demo").await;
    assert_eq!(catalog["items"][0]["versionLabel"], "v1");
    let raw = site
        .raw("GET", "/market/search?q=limited", Value::Null, "")
        .await;
    assert_eq!(raw.0, 429);
    assert_eq!(raw.1[header::RETRY_AFTER], "19");
    assert_eq!(raw.2["reason"], "server_busy");
    let public = site.get("/market/public").await;
    assert_eq!(public["fallback"], false);
    assert_eq!(
        public["items"][0]["sourceUrl"],
        "https://github.com/demo/tools"
    );
    let about =
        json!({"ids":["demo/tools/demo","demo/tools/demo","../outside/demo","a/../b","bad/file"]});
    for _ in 0..2 {
        let summary = site.post("/market/public/about", about.clone()).await;
        assert_eq!(
            summary["about"],
            json!({"demo/tools/demo":"Sample & extra"})
        );
    }
    let public = site.get("/market/public?q=demo").await;
    assert_eq!(public["total"], 2);
    assert_eq!(public["items"][0]["description"], "Sample & extra");
    assert_eq!(control(base, "offline").await["about"], 1);
    let fallback = site.get("/market/public?q=unavailable-test").await;
    assert_eq!(fallback["fallback"], true);
    assert!(fallback["total"].as_u64().unwrap() > 0);
    assert!(fallback["notice"].as_str().unwrap().contains("快照"));
    let local = site.get("/market/search").await;
    assert_eq!(local["fallback"], true);
    assert_eq!(local["items"].as_array().unwrap().len(), 3);
    let item = &local["items"][0];
    let id = item["skillId"].as_str().unwrap();
    let rid = item["releaseId"].as_str().unwrap();
    assert_eq!(
        site.get(&format!("/market/releases/{id}/{rid}")).await["skillId"],
        id
    );
    let local_file = site
        .get(&format!("/market/releases/{id}/{rid}/file?path=SKILL.md"))
        .await;
    assert_eq!(local_file["encoding"], "utf-8");
    site.call("DELETE", &format!("/{id}/add"), Value::Null, 200)
        .await;
    let reenabled = site
        .post("/market/install", json!({"skillId":id,"releaseId":rid}))
        .await;
    assert_eq!(reenabled["skill"]["skillId"], id);
    assert_eq!(reenabled["skill"]["isAdded"], true);
    control(base, "online").await;
}

async fn installations(site: &Site, base: &str) -> Value {
    let first = site.get("/market/releases/market-demo/v1").await;
    assert_eq!(first["name"], "Demo");
    assert!(first.get("downloadUrl").is_none());
    let file = "/market/releases/market-demo/v1/file?path=SKILL.md";
    assert_eq!(site.get(file).await["content"], "# 技能\n\nRelease v1");
    site.call("GET", &format!("{file}&offset=3"), Value::Null, 400)
        .await;
    control(base, "corrupt").await;
    site.call("GET", file, Value::Null, 502).await;
    control(base, "online").await;
    let install = |v: &str| json!({"skillId":"market-demo","releaseId":v});
    let one = site.post("/market/install", install("v1")).await["skill"].clone();
    let id = one["skillId"].as_str().unwrap();
    assert_ne!(id, "market-demo");
    assert_eq!(one["sourceType"], "market");
    assert_eq!(one["sourceRef"], "market-demo");
    assert_eq!(one["marketRelease"]["releaseId"], "v1");
    assert_eq!(one["isPrivate"], true);
    site.call("DELETE", &format!("/{id}/add"), Value::Null, 200)
        .await;
    let same = site.post("/market/install", install("v1")).await;
    assert_eq!(same["skill"]["versionId"], one["versionId"]);
    assert_eq!(same["skill"]["isAdded"], true);
    for (version, expected) in [
        ("wrong-id", 502),
        ("wrong-digest", 409),
        ("bad-file", 409),
        ("future", 400),
        ("unknown", 400),
        ("untrusted", 502),
    ] {
        site.call("POST", "/market/install", install(version), expected)
            .await;
        assert_eq!(
            site.get(&format!("/{id}")).await["skill"]["versionId"],
            one["versionId"]
        );
    }
    assert_eq!(control(base, "online").await["downloads"], 4);
    let fork = site.post("/market/fork", json!({"skillId":id})).await["skill"].clone();
    assert_eq!(fork["sourceType"], "markdown");
    assert_ne!(fork["skillId"], id);
    assert_eq!(fork["isPrivate"], true);
    let key = fork["skillId"].as_str().unwrap();
    let changed=site.call("PUT",&format!("/{key}"),json!({"skillName":"Demo","description":"编辑后的内容","isPrivate":true,"instruction":"改写正文"}),200).await;
    assert_eq!(changed["skill"]["marketRelease"]["releaseId"], "v1");
    assert_eq!(
        site.get(&format!("/{key}/file?path=references/example.txt"))
            .await["file"]["content"],
        "first reference"
    );
    let two = site.post("/market/install", install("v2")).await["skill"].clone();
    assert_eq!(two["skillId"], id);
    assert_ne!(two["versionId"], one["versionId"]);
    assert_eq!(
        site.get(&format!("/{key}")).await["skill"]["instruction"],
        "改写正文"
    );
    let versions = site.get(&format!("/market/versions/{id}")).await;
    assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
    let restored = site
        .post(
            "/market/rollback",
            json!({"skillId":id,"versionId":one["versionId"]}),
        )
        .await;
    assert_eq!(restored["skill"]["sourceCommit"], "v1");
    assert_eq!(restored["skill"]["marketRelease"]["releaseId"], "v1");
    fork
}

const AUTH: &str = "/market/authorization";
const PLANS: &str = "/market/publish-plans";
async fn authorize(site: &Site, other: &Site, db: &Database) {
    assert_eq!(site.get(AUTH).await["connected"], false);
    assert_eq!(
        site.raw("POST", "/market/authorization/start", Value::Null, "")
            .await
            .0,
        403
    );
    let challenge = site.post("/market/authorization/start", json!({})).await;
    assert_eq!(challenge["userCode"], "ABCD");
    assert!(challenge.get("deviceCode").is_none());
    let pending = site.get(AUTH).await;
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["reason"], "authorization_pending");
    assert_eq!(other.get(AUTH).await["connected"], false);
    other
        .call("GET", "/market/submissions", Value::Null, 401)
        .await;
    assert_eq!(site.get(AUTH).await["connected"], true);
    let sealed = records::authorization(db, OWNER).await.unwrap().unwrap();
    assert!(sealed.starts_with("enc:v1:"));
    assert!(!sealed.contains(hub::ACCESS));
    let clear = beeftv_core::crypto::decrypt(db.data_dir(), &sealed).unwrap();
    assert!(clear.contains(hub::ACCESS));
    assert!(!clear.contains(hub::DEVICE));
}
async fn prepare(site: &Site, other: &Site, fork: &Value) -> Value {
    let local=site.post("",json!({"skillName":"本地","description":"新稿","isPrivate":true,"instruction":"# Entry\n\nOriginal body"})).await;
    let id = local["skill"]["skillId"].as_str().unwrap();
    let request = json!({"skillId":id,"publicationTarget":"new","metadata":{"license":"MIT","requirements":["beeftv.canvas"]}});
    assert_eq!(site.raw("POST", PLANS, request.clone(), "").await.0, 403);
    other.call("POST", PLANS, request.clone(), 404).await;
    assert_eq!(site.get(PLANS).await["items"], json!([]));
    for extra in [
        json!({"metadata":{"skillId":id,"license":"MIT"}}),
        json!({"marketSkillId":"implicit"}),
        json!({"publicationTarget":"existing","marketSkillId":id}),
        json!({"publicationTarget":"existing"}),
        json!({"publicationTarget":"other"}),
    ] {
        let mut bad = request.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(
            site.call("POST", PLANS, bad, 400).await["reason"],
            "invalid_publication_target"
        );
    }
    let mut bad = request.clone();
    bad["metadata"]["requirements"] = json!(["text"]);
    assert_eq!(
        site.call("POST", PLANS, bad, 400).await["reason"],
        "invalid_skill_requirements"
    );
    let secret=site.post("",json!({"skillName":"隐私","description":"检查","isPrivate":true,"instruction":"example api_key=not-a-real-key"})).await;
    site.call(
        "POST",
        PLANS,
        json!({"skillId":secret["skill"]["skillId"],"metadata":{"license":"MIT"}}),
        400,
    )
    .await;
    assert_eq!(site.get(PLANS).await["items"], json!([]));
    let from_fork = json!({"skillId":fork["skillId"],"metadata":{}});
    site.call("POST", PLANS, from_fork, 400).await;
    let source = site
        .post(
            PLANS,
            json!({"skillId":fork["skillId"],"metadata":{},"publicationTarget":"new"}),
        )
        .await;
    assert_eq!(source["metadata"]["license"], "MIT");
    assert_eq!(source["source"]["releaseId"], "v1");
    let plan = site.post(PLANS, request.clone()).await;
    let key = plan["planId"].as_str().unwrap();
    assert_eq!(plan["status"], "awaiting_upload_confirmation");
    assert!(plan["metadata"].get("skillId").is_none());
    let mut update = request.clone();
    update["sourcePlanId"] = json!(key);
    update["publicationTarget"] = json!("existing");
    update["marketSkillId"] = json!("update_this");
    let newer = site.post(PLANS, update.clone()).await;
    assert_eq!(newer["metadata"]["skillId"], "update_this");
    assert_ne!(newer["planId"], key);
    assert_eq!(newer["archiveSha256"], plan["archiveSha256"]);
    assert_eq!(site.get(&format!("{PLANS}/{key}")).await, plan);
    other
        .call("GET", &format!("{PLANS}/{key}"), Value::Null, 404)
        .await;
    assert_eq!(other.get(PLANS).await["items"], json!([]));
    site.call("PUT",&format!("/{id}"),json!({"skillName":"新版","description":"编辑","isPrivate":true,"instruction":"# Later\n\nChanged body"}),200).await;
    site.call("POST", PLANS, update, 409).await;
    plan
}

async fn publish(site: &Site, base: &str, plan: &Value) {
    let id = plan["planId"].as_str().unwrap();
    let read = format!("{PLANS}/{id}");
    let upload = format!("{read}/upload");
    let refresh = format!("{read}/refresh");
    let submit = format!("{read}/submit");
    let send = json!({"confirmed":true,"archiveSha256":plan["archiveSha256"]});
    assert_eq!(site.raw("POST", &upload, send.clone(), "").await.0, 403);
    site.call(
        "POST",
        &upload,
        json!({"confirmed":false,"archiveSha256":plan["archiveSha256"]}),
        400,
    )
    .await;
    site.call(
        "POST",
        &upload,
        json!({"confirmed":true,"archiveSha256":"bad"}),
        409,
    )
    .await;
    site.call("POST", &refresh, Value::Null, 400).await;
    assert_eq!(control(base, "lost-upload").await["creates"], 0);
    let failed = site.call("POST", &upload, send.clone(), 502).await;
    assert_eq!(failed["reason"], "upload_response_lost");
    let interrupted = site.get(&read).await;
    assert_eq!(interrupted["status"], "uploading");
    assert_eq!(interrupted["submissionId"], "draft-one");
    let checked = site.post(&upload, send.clone()).await;
    assert_eq!(checked["status"], "awaiting_submit_confirmation");
    assert_eq!(checked["archiveSha256"], plan["archiveSha256"]);
    assert_eq!(checked["instruction"], plan["instruction"]);
    assert_eq!(checked["preview"]["revision"], 2);
    assert_eq!(checked["metadata"]["skillId"], "assigned-remote");
    let before = control(base, "changed").await;
    assert_eq!(before["creates"], 1);
    assert_eq!(before["uploads"], 1);
    let old = json!({"confirmed":true,"revision":2,"previewDigest":"preview-2"});
    site.call("POST", &submit, old.clone(), 409).await;
    let stale = site.get(&read).await;
    assert!(stale["preview"].is_null());
    assert_eq!(stale["status"], "needs_preview");
    control(base, "corrupt").await;
    site.call("POST", &refresh, Value::Null, 409).await;
    assert!(site.get(&read).await["preview"].is_null());
    assert_eq!(control(base, "online").await["submits"], 0);
    let current = site.post(&refresh, Value::Null).await;
    assert_eq!(current["metadata"]["name"], "云端改写");
    assert_eq!(current["instruction"], "# Cloud\n\nEdited online");
    assert_eq!(current["preview"]["revision"], 3);
    assert_eq!(current["archiveSha256"], plan["archiveSha256"]);
    site.call("POST", &submit, old, 409).await;
    let fresh = json!({"confirmed":true,"revision":3,"previewDigest":"preview-3"});
    assert_eq!(site.raw("POST", &submit, fresh.clone(), "").await.0, 403);
    site.call(
        "POST",
        &submit,
        json!({"confirmed":false,"revision":3,"previewDigest":"preview-3"}),
        400,
    )
    .await;
    assert_eq!(control(base, "lost-submit").await["submits"], 0);
    site.call("POST", &submit, fresh.clone(), 502).await;
    let (left, right) = tokio::join!(site.post(&submit, fresh.clone()), site.post(&submit, fresh));
    assert_eq!(left["status"], "submitted");
    assert_eq!(right, left);
    let published = site.get("/market/submissions").await;
    assert_eq!(published["items"][0]["submissionId"], "draft-one");
    let history = site.get(PLANS).await;
    assert!(
        history["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["planId"] == id && row["status"] == "submitted")
    );
    let counts = control(base, "deny-revoke").await;
    assert_eq!(counts["submits"], 1);
    assert_eq!(counts["uploads"], 1);
    site.call("DELETE", AUTH, Value::Null, 503).await;
    assert_eq!(site.get(AUTH).await["connected"], true);
    control(base, "online").await;
    site.call("DELETE", AUTH, Value::Null, 200).await;
    assert_eq!(site.get(AUTH).await["connected"], false);
    site.call("GET", "/market/submissions", Value::Null, 401)
        .await;
}

fn write_private(dir: &std::path::Path, name: &str, body: &Value) {
    fs::create_dir_all(dir).unwrap();
    beeftv_core::crypto::load_or_create_key(dir).unwrap();
    let path = dir.join(name);
    // 使用与应用相同的工作区私有权限建立测试文件，兼容 Windows DACL 和 Unix 0600。
    fs::rename(dir.join(".settings-key"), &path).unwrap();
    fs::write(&path, body.to_string()).unwrap();
    beeftv_core::crypto::verify_private_file(&path).unwrap();
}

async fn go_records(db: &Database, base: &str, plan: &Value) {
    use sha2::{Digest, Sha256};
    let user = "go-account";
    let user_dir = db
        .data_dir()
        .join("skill-market")
        .join(hex::encode(Sha256::digest(user)));
    let grant = json!({"accessToken":hub::ACCESS,"endpoint":format!("{base}/hub"),"expiresAt":chrono::Utc::now()+chrono::Duration::hours(2)});
    write_private(&user_dir, "authorization.json", &grant);
    let mut legacy = plan.clone();
    legacy["planId"] = json!("legacy-plan");
    legacy["publicationTarget"] = json!("");
    legacy["metadata"]["skillId"] = legacy["skillId"].clone();
    write_private(&user_dir.join("plans"), "legacy-plan.json", &legacy);
    let other = Site::new(db, user);
    assert_eq!(other.get(PLANS).await["items"].as_array().unwrap().len(), 1);
    assert_eq!(other.get(PLANS).await["items"][0]["planId"], "legacy-plan");
    assert_eq!(other.get(AUTH).await["connected"], true);
    let sealed = records::authorization(db, user).await.unwrap().unwrap();
    assert!(sealed.starts_with("enc:v1:") && !sealed.contains(hub::ACCESS));
    let failed = other
        .call(
            "POST",
            "/market/publish-plans/legacy-plan/upload",
            json!({"confirmed":true,"archiveSha256":legacy["archiveSha256"]}),
            400,
        )
        .await;
    assert_eq!(failed["reason"], "invalid_publication_target");
    other.call("DELETE", AUTH, Value::Null, 200).await;
    assert_eq!(
        fs::read_to_string(user_dir.join("authorization.json")).unwrap(),
        grant.to_string()
    );
    let reload = Site::new(db, user);
    assert_eq!(reload.get(AUTH).await["connected"], false);
    assert_eq!(
        records::authorization(db, user).await.unwrap(),
        Some(String::new())
    );
    let current = Site::new(db, OWNER);
    assert!(
        current.get(PLANS).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["planId"] != "legacy-plan")
    );
}

#[tokio::test]
async fn assistant_plans_keep_original_canvas_and_owner_only() {
    use beeftv_db::{repo, repo_skill_context::publication};
    let temp = Temp::new();
    let db = temp.open().await;
    let canvas = repo::create_canvas_project(
        db.pool(),
        OWNER,
        None,
        "测试".into(),
        "{}".into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap()
    .id;
    let skill = publication::create(
        &db,
        OWNER,
        Some(&canvas),
        "画布技能",
        "演示",
        repo_skills::Files::from([("SKILL.md".into(), b"# Draft\n\nCanvas proof".to_vec())]),
    )
    .await
    .unwrap();
    let request = json!({"skillId":skill["skillId"],"canvasId":canvas,"publicationTarget":"new",
        "metadata":{"license":"MIT","requirements":[]}});
    let prepared = publication::prepare(&db, OWNER, serde_json::from_value(request).unwrap())
        .await
        .unwrap();
    let plan = &prepared["plan"];
    let site = Site::new(&db, OWNER);
    let other = Site::new(&db, "visitor");
    assert_eq!(site.get(PLANS).await["items"][0]["planId"], plan["planId"]);
    assert_eq!(other.get(PLANS).await["items"], json!([]));
    let copy=site.post(PLANS,json!({"sourcePlanId":plan["planId"],"publicationTarget":"new",
        "skillId":skill["skillId"],"metadata":{"license":"MIT","requirements":[],"description":"更新说明"}})).await;
    assert_eq!(copy["canvasId"], canvas);
    assert_eq!(copy["versionId"], plan["versionId"]);
    assert_eq!(copy["archiveSha256"], plan["archiveSha256"]);
    assert_ne!(copy["planId"], plan["planId"]);
    assert_eq!(site.get(PLANS).await["items"].as_array().unwrap().len(), 2);
    db.pool().close().await;
}

async fn verify_mock(base: &str) {
    let tmp = Temp::new();
    let db = tmp.open().await;
    repo_skills::seed(&db, OWNER).await.unwrap();
    let site = Site::new(&db, OWNER);
    let other = Site::new(&db, "other");
    directory(&site, base).await;
    let fork = installations(&site, base).await;
    authorize(&site, &other, &db).await;
    let plan = prepare(&site, &other, &fork).await;
    drop((other, site));
    db.pool().close().await;
    let db = tmp.open().await;
    let site = Site::new(&db, OWNER);
    assert_eq!(site.get(AUTH).await["connected"], true);
    publish(&site, base, &plan).await;
    go_records(&db, base, &plan).await;
    assert_eq!(
        records::authorization(&db, OWNER).await.unwrap(),
        Some(String::new())
    );
    db.pool().close().await;
}

#[tokio::test]
async fn market_lifecycle_with_isolated_hub() {
    const FLAG: &str = "BEEFTV_SKILLHUB_FIXTURE_CHILD";
    const HUB: &str = "BEEFTV_SKILLHUB_URL";
    const PUBLIC: &str = "CANVAS_PUBLIC_SKILLS_TEST_SERVER";
    if std::env::var(FLAG).as_deref() == Ok("yes") {
        let base = std::env::var(PUBLIC).unwrap();
        let addr = base
            .strip_prefix("http://")
            .unwrap()
            .parse::<std::net::SocketAddr>()
            .unwrap();
        assert!(addr.ip().is_loopback() && addr.port() != 0);
        assert_eq!(std::env::var(HUB).unwrap(), format!("{base}/hub"));
        verify_mock(&base).await;
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = std::sync::Arc::new(tokio::sync::Mutex::new(hub::Hub::default()));
    state.lock().await.origin.clone_from(&base);
    let app = Router::new().fallback(hub::serve).with_state(state.clone());
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "market_lifecycle_with_isolated_hub",
            "--nocapture",
        ])
        .env(FLAG, "yes")
        .env(HUB, format!("{base}/hub"))
        .env(PUBLIC, &base)
        .env("CANVAS_ALLOWED_PRIVATE_UPSTREAM_HOSTS", "127.0.0.1")
        .env_remove("BEEFTV_SKILLHUB_TRUSTED_KEYS")
        .env_remove("BEEFTV_SKILLHUB_REQUIRE_SIGNATURE")
        .output()
        .await
        .unwrap();
    mock.abort();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let stats = state.lock().await;
    assert_eq!(stats.polls, 2);
    assert_eq!(stats.revoked, 2);
    assert_eq!(stats.submits, 1);
}
