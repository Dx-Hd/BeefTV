#[allow(dead_code)]
mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, repo, repo_project_assets as assets, repo_project_shots as shots};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use support::request;

const USER: &str = "shot-owner";
const OTHER: &str = "shot-other";

struct Fixture {
    db: Database,
    app: Router,
    foreign: Router,
    project: String,
    a: String,
    b: String,
}

fn key(row: &Value, name: &str) -> String {
    row[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("缺少 {name}，收到 {row}"))
        .to_owned()
}

fn app(db: &Database, owner: &str) -> Router {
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
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.to_owned(), None));
    build_router(AppState {
        db: db.clone(),
        workspace_id: owner.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    })
}

impl Fixture {
    async fn new() -> Self {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let project = repo::create_project(
            db.pool(),
            USER,
            repo::CreateProjectInput {
                name: "镜头审校".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
        let unit = |position| {
            repo::create_project_unit(
                db.pool(),
                USER,
                &project,
                repo::CreateProjectUnitInput {
                    title: format!("第 {} 章", position + 1),
                    position,
                    ..Default::default()
                },
            )
        };
        let a = unit(0).await.unwrap().id;
        let b = unit(1).await.unwrap().id;
        let app = app(&db, USER);
        let foreign = self::app(&db, OTHER);
        Self {
            db,
            app,
            foreign,
            project,
            a,
            b,
        }
    }
    async fn revision(&self) -> i64 {
        repo::get_project(self.db.pool(), USER, &self.project)
            .await
            .unwrap()
            .unwrap()
            .revision
    }
    async fn read(&self, unit: Option<&str>) -> Value {
        let mut tx = self.db.pool().begin().await.unwrap();
        shots::read_in(&mut tx, USER, &self.project, unit)
            .await
            .unwrap()
    }
    async fn invoke(
        &self,
        foreign: bool,
        method: Method,
        path: &str,
        body: Value,
        expect: StatusCode,
    ) -> Value {
        let target = format!("/api/projects/{}{}", self.project, path);
        let app = if foreign { &self.foreign } else { &self.app };
        let (status, result) =
            request(app, method, &target, "", (!body.is_null()).then_some(body)).await;
        assert_eq!(status, expect, "{target}: {result}");
        assert_eq!(result["code"] == 0, expect.is_success(), "{result}");
        if expect.is_success() {
            result["data"].clone()
        } else {
            result
        }
    }
    async fn ok(&self, method: Method, path: &str, body: Value) -> Value {
        self.invoke(false, method, path, body, StatusCode::OK).await
    }
    async fn create(&self, unit: &str) -> Value {
        self.ok(Method::POST,"/shots",json!({"unitId":unit,"title":"开场","status":"ready","durationMs":3000,
            "revision":{"plotDescription":" 夜景 ","actionBeats":[{"time":1,"movement":"转身"}],"dialogue":"别动"}})).await["shot"].clone()
    }
    async fn version(&self) -> (String, String) {
        let asset = repo::create_asset(
            self.db.pool(),
            USER,
            "image".into(),
            "prop".into(),
            "相机".into(),
            "{}".into(),
            String::new(),
        )
        .await
        .unwrap();
        let linked = assets::link(
            self.db.pool(),
            USER,
            &self.project,
            json!({"assetId":asset.id}),
        )
        .await
        .unwrap();
        let version = key(&linked["asset"], "primaryVersionId");
        (asset.id, version)
    }
    async fn task(&self, unit: &str, operation: &str, user: &str) -> String {
        let input = json!({"metadata":{"chapterId":unit}});
        let task = repo::create_task(
            self.db.pool(),
            user,
            repo::CreateTaskInput {
                project_id: self.project.clone(),
                task_type: "text".into(),
                client_operation_id: None,
                prompt: "测试回执".into(),
                operation: operation.into(),
                provider: String::new(),
                model: String::new(),
                input_json: input.to_string(),
            },
        )
        .await
        .unwrap();
        let claimed = repo::claim_next_queued_task(self.db.pool())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, task.id);
        assert!(
            repo::complete_task_succeeded(
                self.db.pool(),
                &task.id,
                r#"{"text":"已完成分镜草稿"}"#,
                ""
            )
            .await
            .unwrap()
        );
        task.id
    }
}

#[tokio::test]
async fn revisions_are_append_only_and_another_workspace_cannot_access_them() {
    let f = Fixture::new().await;
    let base = f.revision().await;
    let created = f.create(&f.a).await;
    let shot = key(&created, "id");
    let path = format!("/shots/{shot}/revisions");
    assert_eq!(created["description"], "夜景");
    assert_eq!(created["durationMs"], 3000);
    let r = f
        .ok(
            Method::POST,
            &path,
            json!({"dialogue":"看镜头","cameraAngle":"俯拍","imagePrompt":"街灯"}),
        )
        .await;
    assert_eq!(r["revision"]["version"], 2);
    assert_eq!(r["revision"]["plotDescription"], "夜景");
    assert_eq!(r["revision"]["durationMs"], 3000);
    assert_eq!(r["shot"]["status"], "draft");
    let edited=f.ok(Method::POST,"/shots",json!({"id":shot,"title":"新版开场","description":"清晨","position":3,"durationMs":2500})).await;
    assert_eq!(edited["shot"]["unitId"], f.a);
    let current = f.read(Some(&f.a)).await;
    let revs = current["shotRevisions"].as_array().unwrap();
    assert_eq!(revs.len(), 3);
    assert_eq!(revs[0]["id"], created["currentRevisionId"]);
    assert_eq!(revs[0]["dialogue"], "别动");
    assert_eq!(
        serde_json::from_str::<Value>(&key(&revs[0], "actionBeatsJson")).unwrap()[0]["movement"],
        "转身"
    );
    assert_eq!(revs[1]["cameraAngle"], "俯拍");
    assert_eq!(revs[2]["version"], 3);
    assert_eq!(current["shots"][0]["currentRevisionId"], revs[2]["id"]);
    let detail = f.ok(Method::GET, "", Value::Null).await;
    assert_eq!(detail["shotRevisions"], current["shotRevisions"]);
    assert_eq!(detail["shots"], current["shots"]);
    assert_eq!(f.revision().await, base + 3);
    f.invoke(
        true,
        Method::POST,
        &path,
        json!({"dialogue":"越权"}),
        StatusCode::NOT_FOUND,
    )
    .await;
    f.invoke(
        true,
        Method::DELETE,
        &format!("/shots/{shot}"),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;
    f.invoke(
        false,
        Method::POST,
        &path,
        json!({"durationMs":-1}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    f.invoke(
        false,
        Method::POST,
        "/shots",
        json!({"title":"x","description":"x","status":"unknown"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    {
        let mut tx = f.db.pool().begin().await.unwrap();
        assert!(
            shots::read_in(&mut tx, OTHER, &f.project, None)
                .await
                .is_err()
        );
    }
    assert_eq!(f.read(Some(&f.a)).await, current);
    assert_eq!(f.revision().await, base + 3);
}

#[tokio::test]
async fn replace_checks_revision_and_id_set_rolls_back_and_renumbers_only_its_chapter() {
    let f = Fixture::new().await;
    let isolated = f.create(&f.b).await;
    let path = format!("/units/{}/shots", f.a);
    let initial = f.revision().await;
    let input = json!({"expectedRevision":initial,"expectedShotIds":[],"shots":[
        {"title":"近景","description":"入画","durationMs":3000},
        {"title":"中景","description":"停顿","durationMs":2000},
        {"title":"全景","description":"出画","durationMs":4000}]});
    let applied = f.ok(Method::PUT, &path, input.clone()).await;
    assert_eq!(applied["shots"][2]["position"], 2);
    assert_eq!(f.revision().await, initial + 1);
    let ids: Vec<_> = applied["shots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| key(v, "id"))
        .collect();
    let conflict = f
        .invoke(
            false,
            Method::PUT,
            &path,
            input.clone(),
            StatusCode::CONFLICT,
        )
        .await;
    assert_eq!(conflict["reason"], "project_unit_shots_changed");
    let mut body = json!({"expectedRevision":initial+1,"expectedShotIds":ids,"shots":[
        {"title":"新镜","description":"有效输入"},{"title":"无效","description":"  "}]});
    let before = f.read(None).await;
    f.invoke(
        false,
        Method::PUT,
        &path,
        body.clone(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(f.read(None).await, before);
    assert_eq!(f.revision().await, initial + 1);
    body["shots"][1]["description"] = json!("有效输入");
    f.ok(
        Method::POST,
        &format!("/shots/{}/revisions", ids[0]),
        json!({"plotDescription":"手动修订"}),
    )
    .await;
    let stale = f
        .invoke(
            false,
            Method::PUT,
            &path,
            body.clone(),
            StatusCode::CONFLICT,
        )
        .await;
    assert_eq!(stale["reason"], "project_revision_conflict");
    assert_eq!(
        f.read(Some(&f.a)).await["shots"][0]["description"],
        "手动修订"
    );
    f.ok(Method::DELETE, &format!("/shots/{}", ids[1]), Value::Null)
        .await;
    let after = f.read(Some(&f.a)).await;
    assert_eq!(after["shots"].as_array().unwrap().len(), 2);
    assert_eq!(after["shots"][1]["id"], ids[2]);
    assert_eq!(after["shots"][1]["position"], 1);
    assert_eq!(after["shotRevisions"].as_array().unwrap().len(), 3);
    assert_eq!(f.read(Some(&f.b)).await["shots"][0], isolated);
    body["expectedRevision"] = json!(f.revision().await);
    body["expectedShotIds"] = json!([ids[2], ids[0]]);
    f.ok(Method::PUT, &path, body).await;
    assert_eq!(
        f.read(Some(&f.a)).await["shotRevisions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(f.read(Some(&f.b)).await["shots"][0], isolated);
}

#[tokio::test]
async fn references_stay_on_the_chosen_asset_version_and_block_removal() {
    let f = Fixture::new().await;
    let shot = f.create(&f.a).await;
    let (asset, version) = f.version().await;
    let path = format!("/shots/{}/assets", key(&shot, "id"));
    let link = json!({"assetVersionId":version,"role":"reference"});
    let original = f.ok(Method::POST, &path, link.clone()).await;
    assert_eq!(f.ok(Method::POST, &path, link.clone()).await, original);
    let reference = key(&original["reference"], "id");
    let second = assets::version(
        f.db.pool(),
        USER,
        &f.project,
        &asset,
        json!({"definitionJson":"{}","prompt":"另一个版本"}),
    )
    .await
    .unwrap();
    assert_ne!(second["version"]["id"], version);
    let prior = f.read(Some(&f.a)).await;
    assert_eq!(prior["shotReferences"].as_array().unwrap().len(), 1);
    assert_eq!(prior["shotReferences"][0]["assetVersionId"], version);
    let workspace = f
        .ok(
            Method::GET,
            &format!("/units/{}/workspace", f.a),
            Value::Null,
        )
        .await;
    let pinned = &workspace["shotReferences"][0];
    assert_eq!(pinned["asset"]["id"], asset);
    assert_eq!(pinned["referencedVersion"]["id"], version);
    assert_eq!(pinned["referencedVersion"]["version"], 1);
    assert_eq!(pinned["referencedVersion"]["representations"], json!([]));
    assert!(
        assets::mutate_asset(f.db.pool(), USER, &f.project, &asset, None)
            .await
            .is_err()
    );
    let revision = f.revision().await;
    f.invoke(
        true,
        Method::DELETE,
        &format!("{path}/{reference}"),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;
    f.invoke(
        false,
        Method::POST,
        &path,
        json!({"assetVersionId":version,"role":"unknown"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    f.invoke(
        false,
        Method::PUT,
        &format!("/units/{}/shots", f.a),
        json!({
            "expectedRevision":revision,"expectedShotIds":[shot["id"]],"shots":[
            {"title":"已生成","description":"第一镜","assetVersionIds":[version]},
            {"title":"跨项目","description":"第二镜","assetVersionIds":["not-linked"]}]
        }),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(f.read(Some(&f.a)).await, prior);
    assert_eq!(f.revision().await, revision);
    f.ok(Method::DELETE, &format!("{path}/{reference}"), Value::Null)
        .await;
    assert_eq!(f.read(Some(&f.a)).await["shotReferences"], json!([]));
    assets::mutate_asset(f.db.pool(), USER, &f.project, &asset, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn chapter_apply_replays_real_owned_receipt_even_after_project_revision_advanced() {
    let f = Fixture::new().await;
    let path = format!("/units/{}/shots", f.a);
    let rev = f.revision().await;
    let source = f.task(&f.a, "storyboard", USER).await;
    let req = json!({"expectedShotIds":[],"expectedRevision":rev,"sourceTaskId":source,"shots":[
        {"title":" 01 ","description":"入场","durationMs":2000,"revision":{"dialogue":"开始","actionBeats":[{"at":1}]},"assetVersionIds":[]}
    ]});
    for (task, expected) in [
        (
            f.task(&f.a, "storyboard", OTHER).await,
            StatusCode::NOT_FOUND,
        ),
        (
            f.task(&f.b, "storyboard", USER).await,
            StatusCode::FORBIDDEN,
        ),
        (f.task(&f.a, "text", USER).await, StatusCode::FORBIDDEN),
    ] {
        let mut bad = req.clone();
        bad["sourceTaskId"] = json!(task);
        f.invoke(false, Method::PUT, &path, bad, expected).await;
    }
    let (left, right) = tokio::join!(
        f.ok(Method::PUT, &path, req.clone()),
        f.ok(Method::PUT, &path, req.clone())
    );
    assert_eq!(left, right);
    assert_eq!(f.revision().await, rev + 1);
    let mut changed = req;
    changed["shots"][0]["revision"]["dialogue"] = json!("改变了原操作");
    f.invoke(false, Method::PUT, &path, changed, StatusCode::CONFLICT)
        .await;
    assert_eq!(f.revision().await, rev + 1);
    let receipt = f
        .ok(
            Method::GET,
            &format!("/chapter-apply-receipts?taskIds={source}"),
            Value::Null,
        )
        .await;
    assert_eq!(receipt["receipts"][0]["taskId"], source);
    assert_eq!(receipt["receipts"][0]["kind"], "storyboard");
    assert_eq!(f.read(Some(&f.a)).await["shots"], left["shots"]);
}
