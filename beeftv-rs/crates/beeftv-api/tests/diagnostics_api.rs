#[allow(dead_code)]
mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_domain::diagnostics::probe_storage;
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read},
};
use support::{register, request};
use tower::ServiceExt;
use uuid::Uuid;

const ENV: &str = "/api/diagnostics/environment";
const PREVIEW: &str = "/api/diagnostics/preview";
const EXPORT: &str = "/api/diagnostics/export";
const SECRET: &str = "never-include-credential-or-path";
struct Site {
    app: Router,
    db: Database,
    worker: TaskWorkerHandle,
    owner: String,
    admin: String,
}

impl Site {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-diagnostic-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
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
            owner.clone(),
            Some(worker.clone()),
        ));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: owner.clone(),
            text_replay,
            storage,
            plugin_registry,
            worker: worker.clone(),
            agent,
            security: SecurityConfig {
                require_auth: true,
                ..SecurityConfig::default()
            },
            rate_limiter: RateLimiter::new(),
        });
        let admin = register(&app, "diagowner").await;
        Self {
            app,
            db,
            worker,
            owner,
            admin,
        }
    }
    async fn post(&self, path: &str, input: Value) -> Value {
        let (status, res) = request(&self.app, Method::POST, path, &self.admin, Some(input)).await;
        assert_eq!(status, StatusCode::OK, "{res}");
        assert_eq!(res["code"], 0);
        res["data"].clone()
    }
    async fn archive(&self, input: Value) -> BTreeMap<String, String> {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post(EXPORT)
                    .header("authorization", format!("Bearer {}", self.admin))
                    .header("content-type", "application/json")
                    .body(Body::from(input.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers["content-type"], "application/zip");
        assert!(
            headers["cache-control"]
                .to_str()
                .unwrap()
                .contains("no-store")
        );
        assert_eq!(headers["x-diagnostic-schema-version"], "3");
        let id = headers["x-diagnostic-bundle-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let name = headers["content-disposition"].to_str().unwrap();
        assert!(id.starts_with("DIAG_") && name.ends_with(&format!("{id}.zip\"")));
        let bytes = to_bytes(response.into_body(), 10 << 20).await.unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut files = BTreeMap::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            assert!(entry.enclosed_name().is_some());
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            for forbidden in [
                SECRET,
                "internal.invalid",
                "private-task-id",
                "secret_prompt",
                "forbidden-body",
                "session-cookie",
                "apikey_test",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "{} contains restricted text",
                    entry.name()
                );
            }
            files.insert(entry.name().to_string(), text);
        }
        assert!(files["manifest.json"].contains(&id));
        files
    }
    async fn finish(self) {
        let dir = self.db.data_dir().to_owned();
        self.worker.shutdown();
        self.db.pool().close().await;
        drop(self);
        fs::remove_dir_all(dir).unwrap();
    }
}

fn status<'a>(doc: &'a Value, id: &str) -> &'a str {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()["status"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn environment_measures_real_writes_repairs_and_runtime() {
    let memory = Database::open_in_memory().await.unwrap();
    let health = probe_storage(&memory, false).await;
    assert!(health.data && health.storage && health.temporary);
    let s = Site::start().await;
    let root = s.db.data_dir();
    fs::write(root.join("resources"), SECRET).unwrap();
    fs::write(
        root.join("reference-storage.json"),
        format!("https://internal.invalid/{SECRET}"),
    )
    .unwrap();
    fs::write(root.join("model-config.json"), SECRET).unwrap();
    let checks = s.post(ENV, json!({"repair":false})).await;
    for (path, body) in [
        (ENV, json!({"repair":true,"extra":"a".repeat(1024)})),
        (PREVIEW, json!({"description":"b".repeat(4<<20)})),
    ] {
        let (code, _) = request(&s.app, Method::POST, path, &s.admin, Some(body)).await;
        assert_eq!(code, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
    }
    assert_eq!(status(&checks, "storage"), "error");
    assert_eq!(status(&checks, "reference-storage"), "error");
    assert_eq!(status(&checks, "database"), "pass");
    assert_eq!(status(&checks, "storage-write"), "pass");
    assert_eq!(status(&checks, "directory-tmp"), "warning");
    assert_eq!(status(&checks, "task-worker"), "pass");
    assert!(checks["catalog"]["cases"].as_array().unwrap().len() > 1);
    assert!(!checks.to_string().contains(SECRET));
    assert!(!probe_storage(&s.db, false).await.storage);
    assert!(!root.join("tmp").exists());
    s.worker.shutdown();
    let fixed = s.post(ENV, json!({"repair":true})).await;
    assert_eq!(status(&fixed, "directory-tmp"), "repaired");
    assert_eq!(status(&fixed, "directory-downloads"), "repaired");
    assert_eq!(status(&fixed, "storage"), "error");
    assert_eq!(status(&fixed, "task-worker"), "warning");
    assert!(root.join("tmp").is_dir() && root.join("downloads").is_dir());
    assert_eq!(fs::read_to_string(root.join("resources")).unwrap(), SECRET);
    let files = s.archive(json!({})).await;
    assert_eq!(
        status(&json_doc(&files["context/environment.json"]), "storage"),
        "error"
    );
    assert_eq!(
        json_doc(&files["manifest.json"])["collectors"]["modelConfig"]["status"],
        "failed"
    );
    assert!(files["findings.json"].contains("storage"));
    fs::remove_file(root.join("resources")).unwrap();
    fs::create_dir(root.join("resources")).unwrap();
    assert!(probe_storage(&s.db, false).await.storage);
    fs::remove_dir(root.join("resources")).unwrap();
    sqlx::query("INSERT INTO resources(id,user_id,status,created_at,updated_at) VALUES('lost',?,'ready',datetime('now'),datetime('now'))")
        .bind(&s.owner).execute(s.db.pool()).await.unwrap();
    assert!(!probe_storage(&s.db, false).await.storage);
    s.finish().await;
}

fn json_doc(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn protected_zip_redacts_and_correlates_scoped_evidence() {
    let s = Site::start().await;
    let peer = register(&s.app, "diagpeer").await;
    for path in [ENV, PREVIEW, EXPORT, "/api/diagnostics"] {
        let get = path == "/api/diagnostics";
        let (status, _) = request(
            &s.app,
            if get { Method::GET } else { Method::POST },
            path,
            &peer,
            (!get).then(|| json!({"repair":true})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    for (owner, id, task) in [
        (&*s.owner, "canvas", "private-task-id"),
        ("other-owner", "foreign-canvas", "foreign-task"),
    ] {
        sqlx::query("INSERT INTO canvas_projects(id,user_id,created_at,updated_at) VALUES(?,?,datetime('now'),datetime('now'))")
            .bind(id).bind(owner).execute(s.db.pool()).await.unwrap();
        sqlx::query("INSERT INTO tasks(id,user_id,project_id,type,status,stage,prompt,provider,provider_request_id,error,result_json,created_at,updated_at)
            VALUES(?,?,?,'video','failed','failed','secret_prompt',?,'forbidden-body','https://internal.invalid/',?,datetime('now','-2 days'),datetime('now'))")
            .bind(task).bind(owner).bind(id).bind(SECRET).bind(json!({"resourceId":"res","url":"https://internal.invalid/"}).to_string())
            .execute(s.db.pool()).await.unwrap();
    }
    let pool = s.db.pool();
    sqlx::query(
        "INSERT INTO resources (id,user_id,status,kind,object_key,size,created_at,updated_at)
        VALUES('res',?,'ready','video','folder/file.mp4',4,datetime('now'),datetime('now'))",
    )
    .bind(&s.owner)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO task_bindings (id,user_id,task_id,canvas_project_id,node_id,delivered_resource_id,created_at,updated_at)
        VALUES('binding',?,'private-task-id','canvas',?,'res',datetime('now'),datetime('now'))")
        .bind(&s.owner).bind(SECRET).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO rs_assistant_turns (id,user_id,canvas_id,session_id,request_id,input_hash,permission_mode,status,seq,input_json,scope_rev,created_at,updated_at)
        VALUES('turn',?,'canvas','session','req','hash','default','completed',1,?,1,datetime('now'),datetime('now'))")
        .bind(&s.owner).bind(SECRET).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO rs_assistant_continuations (id,user_id,canvas_id,session_id,proposal_id,source_turn_id,permission_mode,scope_rev,request_id,kind,state,source_json,task_json,message,created_at,updated_at)
        VALUES('entry',?,'canvas','session','prop','turn','default',1,'req','task','waiting','{}','[\"private-task-id\"]',?,datetime('now'),datetime('now'))")
        .bind(&s.owner).bind(SECRET).execute(pool).await.unwrap();
    let root = s.db.data_dir();
    fs::create_dir_all(root.join("resources/folder")).unwrap();
    fs::write(root.join("resources/folder/file.mp4"), b"data").unwrap();
    let now = Utc::now();
    let stamp = (now - Duration::seconds(1)).to_rfc3339();
    fs::write(root.join("update.log"),format!("{stamp} v1.2.3 download failed: timeout https://internal.invalid/?key={SECRET}\n{stamp} v1.2.3 {SECRET}\n")).unwrap();
    beeftv_core::model_config::save(root,json!({"channels":[{"id":SECRET,"name":SECRET,"apiKey":"apikey_test","headers":[{"name":"Authorization","value":SECRET}],"baseUrl":"https://internal.invalid/","models":[SECRET]}]}),1).unwrap();
    let input = json!({"taskId":"private-task-id","description":SECRET,"runtime":{"browser":SECRET,"buildCommit":SECRET,"appVersion":SECRET,"capabilities":{"webGL":false,"apiKey":SECRET}},
        "clientEvents":[{"timestamp":stamp,"taskId":"private-task-id","id":SECRET,"message":format!("timeout {SECRET}"),
            "level":"warning","reason":SECRET,"route":"https://internal.invalid","stack":SECRET,"category":"request","code":SECRET,"httpStatus":500,"cookie":"session-cookie"},
            {"timestamp":stamp,"taskId":"foreign-task","id":"b","level":"error"},
            {"timestamp":"2020-02-01T00:00:00Z","taskId":"private-task-id","id":"b","level":"error"}]});
    for bad in [
        json!({"taskId":"foreign-task"}),
        json!({"projectId":"foreign-canvas"}),
        json!({"projectId":"foreign-canvas","taskId":"private-task-id"}),
        json!({"from":"bad"}),
        json!({"from":"2020-01-01T00:00:00Z"}),
    ] {
        assert_eq!(
            request(&s.app, Method::POST, PREVIEW, &s.admin, Some(bad))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let preview = s.post(PREVIEW, input.clone()).await;
    for key in [
        "taskCount",
        "canvasBindingCount",
        "resourcesCount",
        "assistantTurnCount",
        "assistantEvidenceCount",
        "taskLogCount",
        "backendEventCount",
    ] {
        assert_eq!(preview[key], 1, "{key}: {preview}");
    }
    assert_eq!(preview["collectors"]["clientEvents"]["records"], 1);
    assert_eq!(preview["collectors"]["upstreamCalls"]["status"], "complete");
    assert_eq!(preview["collectors"]["upstreamCalls"]["records"], 0);
    sqlx::query("ALTER TABLE api_call_logs RENAME TO old_api_calls").execute(pool).await.unwrap();
    let missing = s.post(PREVIEW, input.clone()).await;
    assert_eq!(missing["collectors"]["upstreamCalls"]["status"], "unavailable");
    sqlx::query("ALTER TABLE old_api_calls RENAME TO api_call_logs").execute(pool).await.unwrap();
    assert_eq!(preview["collectors"]["tasks"]["scope"], "task_history");
    assert_eq!(preview["updateLog"]["lines"], 1);
    assert!(!preview.to_string().contains(SECRET));
    let files = s.archive(input).await;
    let manifest = json_doc(&files["manifest.json"]);
    assert_eq!(manifest["counts"]["clientEvents"], 1);
    let task = json_doc(&files["backend/tasks.jsonl"]);
    assert_eq!(manifest["taskId"], task["id"]);
    assert_eq!(
        task["id"],
        json_doc(&files["client/events.jsonl"])["taskId"]
    );
    assert_eq!(
        json_doc(&files["client/events.jsonl"])["message"],
        "timeout"
    );
    assert_eq!(
        json_doc(&files["backend/resources.jsonl"])["fileStatus"],
        "present"
    );
    assert_eq!(json_doc(&files["backend/resources.jsonl"])["fileSize"], 4);
    assert_eq!(
        json_doc(&files["context/model-config.json"])["channelCount"],
        1
    );
    assert_eq!(
        json_doc(&files["context/runtime.json"])["capabilities"]["webGL"],
        false
    );
    assert!(files["desktop/update.log"].contains("timeout"));
    assert!(files["findings.json"].contains("task_failed"));
    let unscoped = s.post(PREVIEW, json!({})).await;
    assert_eq!(unscoped["taskCount"], 1);
    assert_eq!(unscoped["assistantTurnCount"], 1);
    s.finish().await;
}

#[tokio::test]
async fn exact_totals_and_honest_truncation() {
    let s = Site::start().await;
    sqlx::query("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<505)
        INSERT INTO canvas_projects(id,user_id,created_at,updated_at) SELECT 'c'||n,?,datetime('now'),datetime('now') FROM ids")
        .bind(&s.owner).execute(s.db.pool()).await.unwrap();
    sqlx::query("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<101)
        INSERT INTO tasks(id,user_id,project_id,status,created_at,updated_at)
        SELECT 'job'||n,?,'c1','succeeded',datetime('now','-90 minutes'),datetime('now','-1 minutes') FROM ids")
        .bind(&s.owner).execute(s.db.pool()).await.unwrap();
    let (status, data) = request(&s.app, Method::GET, "/api/diagnostics", &s.admin, None).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["data"]["canvasCount"], 505);
    assert_ne!(data["data"]["workspaceId"], s.owner);
    let input = json!({"clientEvents":vec![json!({"timestamp":Utc::now(),"taskId":"job2","message":SECRET});502]});
    let preview = s.post(PREVIEW, input.clone()).await;
    assert_eq!(preview["taskCount"], 100);
    assert_eq!(preview["willTruncate"], true);
    assert_eq!(preview["collectors"]["tasks"]["omittedAtLeast"], 1);
    assert_eq!(preview["collectors"]["clientEvents"]["omittedAtLeast"], 2);
    let files = s.archive(input).await;
    assert_eq!(files["client/events.jsonl"].lines().count(), 500);
    assert_eq!(files["backend/tasks.jsonl"].lines().count(), 100);
    assert_eq!(json_doc(&files["manifest.json"])["truncated"], true);
    s.finish().await;
}
