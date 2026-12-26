use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use beeftv_agent::{AgentRuntime, skill_context as agent};
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{
    Database, DbConfig, repo,
    repo_skill_context::{Pin, context, package, publication},
    repo_turns,
};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::PathBuf};
use tower::ServiceExt;
use uuid::Uuid;

const USER: &str = "editor";
const SCRIPT: &str = "scripts/summary.js";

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

struct Fixture {
    db: Database,
    dir: Temp,
    canvas: String,
    session: String,
    token: String,
    app: Router,
    pin: Value,
}

impl Fixture {
    async fn new() -> Self {
        let dir = Temp(std::env::temp_dir().join(format!("beeftv-skills-{}", Uuid::new_v4())));
        fs::create_dir(&dir.0).unwrap();
        let db = Database::open(&DbConfig::from_data_dir(&dir.0))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let canvas = repo::create_canvas_project(
            db.pool(),
            USER,
            None,
            "技能工作台".into(),
            "{}".into(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap()
        .id;
        let session = repo::create_agent_session(
            db.pool(),
            USER,
            "技能会话".into(),
            canvas.clone(),
            String::new(),
            String::new(),
            100,
        )
        .await
        .unwrap()
        .id;
        let files = BTreeMap::from([
            (
                "SKILL.md".into(),
                b"# Story\n\nDraft verified shots.".to_vec(),
            ),
            ("references/note.txt".into(), b"reference only".to_vec()),
            (
                SCRIPT.into(),
                b"console.log(args[0], stdin, typeof require, typeof fetch);".to_vec(),
            ),
            (
                "script/tool.py".into(),
                b"print('never run on host')".to_vec(),
            ),
        ]);
        let item = publication::create(&db, USER, Some(&canvas), "剪辑检查", "校验镜头内容", files)
            .await
            .unwrap();
        let pin = Pin::parse(&item).unwrap().identity();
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
        let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), USER.into(), None));
        let token = agent.ui_sessions.issue(USER).unwrap();
        let restored = agent.restored.clone();
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: USER.into(),
            text_replay,
            storage,
            plugin_registry,
            worker,
            agent,
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });
        // 这里直接插入业务轮次，需和聊天入口一样等启动时的历史轮次恢复完成。
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while restored.get().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("启动恢复未完成");
        Self {
            db,
            dir,
            canvas,
            session,
            token,
            app,
            pin,
        }
    }
    fn context(&self) -> String {
        format!("/canvases/{}/skill-context", self.canvas)
    }
    fn change(&self, action: &str, revision: i64, key: &str) -> Value {
        json!({"action":action,"sessionId":self.session,"expectedRevision":revision,"requestId":key,
            "pins":if matches!(action,"activate"|"new_scope"){vec![self.pin.clone()]}else{vec![]}})
    }
    fn request(&self) -> Value {
        let mut req = self.pin.clone();
        req["scriptPath"] = json!(SCRIPT);
        req["canvasId"] = json!(self.canvas);
        req["args"] = json!(["first"]);
        req["stdin"] = json!("selected text");
        req
    }
    async fn turn(&self, permission: &str) -> repo_turns::Turn {
        repo_turns::begin(
            self.db.pool(),
            repo_turns::Admission {
                host_turn: None,
                user: USER,
                canvas: &self.canvas,
                session: &self.session,
                request: &Uuid::new_v4().to_string(),
                permission,
                body: &json!({"message":"测试"}),
                hash: "test",
                continuation: "",
            },
        )
        .await
        .unwrap()
        .0
    }
    async fn bind(&self, turn: &repo_turns::Turn) -> agent::Binding {
        agent::bind(
            &self.db,
            USER,
            &self.canvas,
            &self.session,
            &turn.id,
            std::slice::from_ref(&self.pin),
        )
        .await
        .unwrap()
    }
    async fn finish(&self, turn: &repo_turns::Turn) {
        repo_turns::finish(self.db.pool(), turn, "completed", &json!({"reply":"收到"}))
            .await
            .unwrap();
    }
    async fn http(&self, path: &str, data: Option<Value>, mode: &str) -> (u16, Value) {
        let mut builder = Request::builder()
            .uri(format!("/api/assistant{path}"))
            .method(if data.is_some() { "POST" } else { "GET" })
            .header("content-type", "application/json");
        if mode != "absent" {
            builder = builder.header("x-beeftv-ui-session", &self.token);
        }
        if mode == "delegated" {
            builder = builder.header("x-beeftv-client", "untrusted");
        }
        let res = self
            .app
            .clone()
            .oneshot(
                builder
                    .body(data.map(|v| Body::from(v.to_string())).unwrap_or_default())
                    .unwrap(),
            )
            .await
            .unwrap();
        let code = res.status().as_u16();
        let raw = to_bytes(res.into_body(), 2 << 20).await.unwrap();
        let value: Value = serde_json::from_slice(&raw)
            .unwrap_or_else(|_| panic!("{} {code} {}", path, String::from_utf8_lossy(&raw)));
        assert_eq!(value["code"] == 0, code == 200, "{path} {code} {value}");
        (code, value)
    }
    async fn ui(&self, path: &str, data: Option<Value>, expected: u16) -> Value {
        let (code, body) = self.http(path, data, "ui").await;
        assert_eq!(code, expected, "{path} {body}");
        body["data"].clone()
    }
}

#[tokio::test]
async fn exact_pin_injection_scope_version_conflict_and_receipts_survive_tampering() {
    let f = Fixture::new().await;
    let path = f.context();
    let status = format!("{path}?sessionId={}", f.session);
    let initial = f.ui(&status, None, 200).await;
    assert_eq!(initial["revision"], 0);
    let activate = f.change("activate", 0, "pin:first");
    let active = f.ui(&path, Some(activate.clone()), 200).await;
    assert_eq!(active["activePins"][0]["skillName"], "剪辑检查");
    assert_eq!(active["revision"], 1);
    let duplicate = f.ui(&path, Some(activate.clone()), 200).await;
    assert_eq!(active, duplicate);
    let bad = f
        .http(&path, Some(f.change("clear", 1, "pin:first")), "ui")
        .await;
    assert_eq!(bad.0, 409);
    assert_eq!(bad.1["reason"], "skill_context_request_conflict");
    f.ui(&path, Some(f.change("clear", 0, "pin:stale")), 409)
        .await;
    f.ui(
        &format!("/canvases/another/skill-context?sessionId={}", f.session),
        None,
        404,
    )
    .await;
    let doc = agent::read(&f.db, USER, "skill.get", &f.pin).await.unwrap();
    assert!(
        doc["instruction"]
            .as_str()
            .unwrap()
            .contains("Draft verified")
    );
    assert_eq!(doc["files"].as_array().unwrap().len(), 4);
    assert!(
        agent::read(&f.db, "stranger", "skill.get", &f.pin)
            .await
            .is_err()
    );
    let mut file = f.pin.clone();
    file["path"] = json!("references/note.txt");
    assert_eq!(
        agent::read(&f.db, USER, "skill.file", &file).await.unwrap()["content"],
        "reference only"
    );
    file["path"] = json!("../SKILL.md");
    assert!(agent::read(&f.db, USER, "skill.file", &file).await.is_err());
    let turn = f.turn("canvas").await;
    let binding = agent::bind(&f.db, USER, &f.canvas, &f.session, &turn.id, &[])
        .await
        .unwrap();
    assert!(binding.instruction.contains("Draft verified shots."));
    assert!(!binding.instruction.contains("console.log("));
    let second = publication::create(
        &f.db,
        USER,
        Some(&f.canvas),
        "布局",
        "检查画面",
        BTreeMap::from([("SKILL.md".into(), b"second skill".to_vec())]),
    )
    .await
    .unwrap();
    let extended = agent::supplement(&f.db, USER, &f.canvas, &f.session, &turn.id, &[second])
        .await
        .unwrap();
    assert_eq!(extended.pins.len(), 2);
    let mut altered = f.pin.clone();
    altered["contentHash"] = json!("a".repeat(64));
    assert!(
        agent::supplement(&f.db, USER, &f.canvas, &f.session, &turn.id, &[altered])
            .await
            .is_err()
    );
    let proposal = agent::propose(&f.db, USER, &turn.id, &f.request())
        .await
        .unwrap();
    f.finish(&turn).await;
    let pin = Pin::parse(&f.pin).unwrap();
    let zip = package::archive_path(&f.dir.0, &pin.skill_id, &pin.version_id, false).unwrap();
    fs::write(zip, b"not a zip").unwrap();
    let id = proposal["proposal"]["proposalId"].as_str().unwrap();
    let denied = agent::decide(&f.db, USER, &f.canvas, &turn.id, id, false, false)
        .await
        .unwrap_err();
    assert_eq!(denied.status, 409);
    let refresh = f.change("refresh", 2, "pin:refresh");
    f.ui(&path, Some(refresh), 409).await;
    assert_eq!(f.ui(&path, Some(activate), 200).await, active);
    let cleared = f
        .ui(&path, Some(f.change("clear", 2, "pin:clear")), 200)
        .await;
    assert_eq!(cleared["activePins"], json!([]));
    let history = agent::turn_data(&f.db, USER, &turn.id).await.unwrap();
    assert_eq!(history["skills"].as_array().unwrap().len(), 2);
    assert_eq!(history["scriptProposals"][0]["status"], "skipped");
    f.db.pool().close().await;
}

#[tokio::test]
async fn scripts_require_ui_consent_do_not_reexecute_and_reject_is_terminal() {
    let f = Fixture::new().await;
    let read = f.turn("read-only").await;
    f.bind(&read).await;
    assert_eq!(
        agent::propose(&f.db, USER, &read.id, &f.request())
            .await
            .unwrap_err()
            .status,
        403
    );
    f.finish(&read).await;
    let turn = f.turn("canvas").await;
    f.bind(&turn).await;
    let mut unsupported = f.request();
    unsupported["scriptPath"] = json!("script/tool.lua");
    assert_eq!(
        agent::propose(&f.db, USER, &turn.id, &unsupported)
            .await
            .unwrap_err()
            .status,
        400
    );
    unsupported["scriptPath"] = json!("scripts/../outside.js");
    assert!(
        agent::propose(&f.db, USER, &turn.id, &unsupported)
            .await
            .is_err()
    );
    let first = agent::propose(&f.db, USER, &turn.id, &f.request())
        .await
        .unwrap();
    let duplicate = agent::propose(&f.db, USER, &turn.id, &f.request())
        .await
        .unwrap();
    assert_eq!(first, duplicate);
    assert_eq!(first["status"], "requires_confirmation");
    assert!(first["proposal"].get("stdin").is_none());
    let id = first["proposal"]["proposalId"].as_str().unwrap();
    let route = format!("/turns/{}/script-proposals/{id}", turn.id);
    let mut rejected_req = f.request();
    rejected_req["args"] = json!(["skip"]);
    let rejected = agent::propose(&f.db, USER, &turn.id, &rejected_req)
        .await
        .unwrap();
    let reject_path = format!(
        "/turns/{}/script-proposals/{}",
        turn.id,
        rejected["proposal"]["proposalId"].as_str().unwrap()
    );
    f.finish(&turn).await;
    let body = json!({"canvasId":f.canvas});
    for mode in ["delegated", "absent"] {
        assert_eq!(
            f.http(&format!("{route}/run"), Some(body.clone()), mode)
                .await
                .0,
            403
        );
    }
    f.ui(
        &format!("{route}/run"),
        Some(json!({"canvasId":"another"})),
        404,
    )
    .await;
    let declined = f
        .ui(&format!("{reject_path}/reject"), Some(body.clone()), 200)
        .await;
    assert_eq!(declined["proposal"]["status"], "skipped");
    assert_eq!(declined["result"]["cancelled"], true);
    f.ui(&format!("{reject_path}/run"), Some(body.clone()), 409)
        .await;
    let confirm = format!("{route}/run");
    let result = f.ui(&confirm, Some(body.clone()), 200).await;
    assert_eq!(
        result["result"]["stdout"],
        "first selected text undefined undefined\n"
    );
    assert_eq!(result["proposal"]["status"], "completed");
    let replay = f.ui(&confirm, Some(body), 200).await;
    assert_eq!(result["result"], replay["result"]);
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["woken"], false);
    let records = agent::turn_data(&f.db, USER, &turn.id).await.unwrap();
    assert_eq!(records["scriptProposals"].as_array().unwrap().len(), 2);
    f.db.pool().close().await;
}

#[tokio::test]
async fn one_confirmation_wins_and_new_scope_revokes_exact_session_grants() {
    let f = Fixture::new().await;
    let turn = f.turn("canvas").await;
    f.bind(&turn).await;
    let proposed = agent::propose(&f.db, USER, &turn.id, &f.request())
        .await
        .unwrap();
    f.finish(&turn).await;
    let id = proposed["proposal"]["proposalId"].as_str().unwrap();
    let run = || agent::decide(&f.db, USER, &f.canvas, &turn.id, id, true, false);
    let (a, b) = tokio::join!(run(), run());
    assert_eq!(
        [a, b].iter().filter(|x| matches!(x, Ok((_, true)))).count(),
        1
    );
    let next = f.turn("canvas").await;
    f.bind(&next).await;
    let result = agent::propose(&f.db, USER, &next.id, &f.request())
        .await
        .unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(
        result["result"]["stdout"],
        "first selected text undefined undefined\n"
    );
    f.finish(&next).await;
    let previous = context::current(&f.db, USER, &f.canvas, &f.session)
        .await
        .unwrap();
    let reset = f.change("new_scope", previous.revision, "scope:next");
    let state = f.ui(&f.context(), Some(reset.clone()), 200).await;
    assert_ne!(state["scopeId"], previous.scope_id);
    assert_eq!(state["lifecycle"], "active");
    assert_eq!(f.ui(&f.context(), Some(reset), 200).await, state);
    let last = f.turn("canvas").await;
    f.bind(&last).await;
    assert_eq!(
        agent::propose(&f.db, USER, &last.id, &f.request())
            .await
            .unwrap()["status"],
        "requires_confirmation"
    );
    f.finish(&last).await;
    f.db.pool().close().await;
}

#[tokio::test]
async fn native_scripts_require_exact_consent_or_refuse_without_isolation() {
    let f = Fixture::new().await;
    let item = publication::create(
        &f.db,
        USER,
        Some(&f.canvas),
        "脚本约束",
        "固定参数运算",
        BTreeMap::from([
            ("SKILL.md".into(), b"Test approved computations".to_vec()),
            (
                "scripts/check.py".into(),
                b"import sys\nprint(sys.argv[1]+':'+sys.stdin.read().strip())".to_vec(),
            ),
            (
                "scripts/check.sh".into(),
                b"IFS= read -r value; printf '%s:%s\\n' \"$1\" \"$value\"".to_vec(),
            ),
            (
                "script/check.bash".into(),
                b"IFS= read -r value; printf '%s:%s\\n' \"$1\" \"$value\"".to_vec(),
            ),
        ]),
    )
    .await
    .unwrap();
    let pin = Pin::parse(&item).unwrap().identity();
    repo::put_system_setting(
        f.db.pool(),
        "assistant_settings",
        r#"{"skillScriptAutoRun":true}"#,
        USER,
    )
    .await
    .unwrap();
    for (path, interpreter) in [
        ("scripts/check.py", "python3"),
        ("scripts/check.sh", "bash"),
        ("script/check.bash", "bash"),
    ] {
        let mut meta = pin.clone();
        meta["path"] = json!(path);
        let available = agent::read(&f.db, USER, "skill.file", &meta).await.unwrap()["executionSupported"]
            == true;
        let first = f.turn("canvas").await;
        agent::bind(
            &f.db,
            USER,
            &f.canvas,
            &f.session,
            &first.id,
            std::slice::from_ref(&pin),
        )
        .await
        .unwrap();
        let mut call = pin.clone();
        call["canvasId"] = json!(f.canvas);
        call["scriptPath"] = json!(path);
        call["args"] = json!(["approved"]);
        call["stdin"] = json!("data\n");
        let result = agent::propose(&f.db, USER, &first.id, &call).await;
        f.finish(&first).await;
        if !available {
            assert_eq!(result.unwrap_err().status, 400);
            assert!(
                agent::turn_data(&f.db, USER, &first.id).await.unwrap()["scriptProposals"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            continue;
        }
        let pending = result.unwrap();
        assert_eq!(pending["status"], "requires_confirmation");
        assert_eq!(pending["proposal"]["interpreter"], interpreter);
        let id = pending["proposal"]["proposalId"].as_str().unwrap();
        let (receipt, first_run) =
            agent::decide(&f.db, USER, &f.canvas, &first.id, id, true, false)
                .await
                .unwrap();
        assert!(first_run);
        assert_eq!(receipt["result"]["stdout"], "approved:data\n", "{receipt}");
        let (again, replayed) = agent::decide(&f.db, USER, &f.canvas, &first.id, id, true, false)
            .await
            .unwrap();
        assert!(!replayed);
        assert_eq!(again, receipt);
        let next = f.turn("canvas").await;
        agent::bind(&f.db, USER, &f.canvas, &f.session, &next.id, &[])
            .await
            .unwrap();
        assert_eq!(
            agent::propose(&f.db, USER, &next.id, &call).await.unwrap()["status"],
            "completed"
        );
        call["args"] = json!(["changed"]);
        assert_eq!(
            agent::propose(&f.db, USER, &next.id, &call).await.unwrap()["status"],
            "requires_confirmation"
        );
        call["args"] = json!(["approved"]);
        call["stdin"] = json!("other\n");
        assert_eq!(
            agent::propose(&f.db, USER, &next.id, &call).await.unwrap()["status"],
            "requires_confirmation"
        );
        f.finish(&next).await;
    }
    f.db.pool().close().await;
}
