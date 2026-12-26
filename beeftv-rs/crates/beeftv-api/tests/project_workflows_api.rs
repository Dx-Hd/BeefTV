//! 章节制作记录只绑定原任务和可用素材，测试不连接任何模型上游。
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
use beeftv_db::{Database, repo, repo_project_workflows as workflow};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};

struct Fixture {
    db: Database,
    app: Router,
    owner: String,
    project: String,
    unit: String,
}

impl Fixture {
    async fn new() -> Self {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let project = repo::create_production_project(
            db.pool(),
            &owner,
            repo::CreateProjectInput {
                name: "第一幕".into(),
                ..Default::default()
            },
            "",
            "",
        )
        .await
        .unwrap()
        .id;
        let unit = repo::create_project_unit(
            db.pool(),
            &owner,
            &project,
            repo::CreateProjectUnitInput {
                kind: "chapter".into(),
                title: "第一章".into(),
                source_text: "天边下起了雨。".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
        let storage = LocalResourceStore::from_data_dir(db.data_dir());
        let plugin_registry = PluginRegistry::with_builtins();
        let text_replay = TextReplayHub::new();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            1,
        );
        worker.shutdown();
        let agent =
            AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.clone(), Some(worker.clone())));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: owner.clone(),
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
            app,
            owner,
            project,
            unit,
        }
    }
    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        support::request(
            &self.app,
            method,
            &format!("/api/projects/{}{path}", self.project),
            "",
            (!body.is_null()).then_some(body),
        )
        .await
    }
    async fn api(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, envelope) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {envelope}");
        assert_eq!(envelope["code"], 0);
        envelope["data"].clone()
    }
    async fn create(&self) -> Value {
        self.api(Method::POST, "/workflows", json!({"unitId":self.unit}))
            .await["workflow"]
            .clone()
    }
    async fn workspace(&self) -> Value {
        self.api(
            Method::GET,
            &format!("/units/{}/workspace", self.unit),
            Value::Null,
        )
        .await
    }
    async fn shot(&self) -> Value {
        self.api(
            Method::POST,
            "/shots",
            json!({"unitId":self.unit,"title":"雨中","durationMs":3000,
            "revision":{"plotDescription":"走在雨中","durationMs":3000}}),
        )
        .await["shot"]
            .clone()
    }
    async fn revise(&self, shot: &Value) {
        self.api(
            Method::POST,
            &format!("/shots/{}/revisions", shot["id"].as_str().unwrap()),
            json!({"plotDescription":"改为雨停","durationMs":3600}),
        )
        .await;
    }
    async fn canvas(&self, id: &str, project: &str) {
        repo::create_canvas_project(
            self.db.pool(),
            &self.owner,
            Some(id.to_owned()),
            "画布".into(),
            json!({"id":id,"nodes":[],"connections":[]}).to_string(),
            project.into(),
            String::new(),
        )
        .await
        .unwrap();
    }
    async fn image(&self, id: &str) {
        repo::create_resource(
            self.db.pool(),
            &self.owner,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: "image".into(),
                provider: "local".into(),
                object_key: format!("uploads/{id}.png"),
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: 512,
                width: 960,
                height: 540,
                duration_ms: 0,
                etag: String::new(),
            },
        )
        .await
        .unwrap();
    }
    async fn task(&self, holder: &str, input: Value) -> String {
        let task = repo::create_task(
            self.db.pool(),
            &self.owner,
            repo::CreateTaskInput {
                project_id: holder.to_owned(),
                client_operation_id: None,
                task_type: "canvas_image".into(),
                prompt: "雨中场景".into(),
                operation: "image".into(),
                provider: String::new(),
                model: "local-test".into(),
                input_json: input.to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            repo::claim_next_queued_task(self.db.pool())
                .await
                .unwrap()
                .unwrap()
                .id,
            task.id
        );
        task.id
    }
    async fn complete(&self, id: &str, result: Value) {
        assert!(
            repo::complete_task_succeeded(self.db.pool(), id, &result.to_string(), "")
                .await
                .unwrap()
        );
    }
    async fn track(&self, id: &str) {
        workflow::capture_task(self.db.pool(), &self.owner, id)
            .await
            .unwrap();
    }
    async fn revision(&self) -> i64 {
        repo::get_project(self.db.pool(), &self.owner, &self.project)
            .await
            .unwrap()
            .unwrap()
            .revision
    }
}

fn key(workflow: &Value, index: usize) -> String {
    workflow["steps"][index]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn chapter_workflow_creation_and_steps_are_versioned_and_gated() {
    let f = Fixture::new().await;
    let before = f.revision().await;
    let (a, b) = tokio::join!(f.create(), f.create());
    assert_eq!(a, b);
    assert_eq!(f.revision().await, before + 1);
    let steps = a["steps"].as_array().unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|v| v["stepKey"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["story", "assets", "storyboard", "previz", "video", "delivery"]
    );
    assert_eq!(steps[0]["status"], "ready");
    assert_eq!(steps[1]["status"], "pending");
    let first = format!("/workflow-steps/{}", key(&a, 0));
    assert_eq!(
        f.call(Method::PATCH, &first, json!({"status":"completed"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    f.api(Method::PATCH, &first, json!({"status":"running"})).await;
    let failed = f
        .api(
            Method::PATCH,
            &first,
            json!({"status":"failed","error":"缺少人物名称"}),
        )
        .await;
    assert_eq!(failed["step"]["error"], "缺少人物名称");
    let workspace = f.workspace().await;
    assert_eq!(workspace["workflows"][0]["instance"]["status"], "failed");
    f.api(Method::PATCH, &first, json!({"status":"running"})).await;
    let changed = f
        .api(
            Method::PATCH,
            &first,
            json!({"status":"completed","outputJson":"{\"reviewed\":true}"}),
        )
        .await;
    assert!(changed["step"]["completedAt"].is_string());
    assert_eq!(f.create().await["steps"][1]["status"], "ready");
    let storyboard = format!("/workflow-steps/{}", key(&a, 2));
    f.api(Method::PATCH, &storyboard, json!({"status":"ready"})).await;
    f.api(Method::PATCH, &storyboard, json!({"status":"running"}))
        .await;
    assert_eq!(
        f.call(Method::PATCH, &storyboard, json!({"status":"completed"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let project = f.api(Method::GET, "", Value::Null).await;
    assert_eq!(project["workflows"].as_array().unwrap().len(), 2);
    assert_eq!(project["workflows"][0]["instance"]["scope"], "project");
}

#[tokio::test]
async fn automatic_outputs_and_failures_remain_bound_to_the_original_shot() {
    let f = Fixture::new().await;
    let flow = f.create().await;
    let shot = f.shot().await;
    let input = json!({"mode":"image","metadata":{"workflowStepId":key(&flow,2),"domainProjectId":f.project,
        "unitId":f.unit,"shotId":shot["id"],"shotRevisionId":shot["currentRevisionId"],"artifactType":"storyboard",
        "role":"output","artifactMetadata":{"angle":"俯拍"},"source":"short-drama-workflow"}});
    let failed = f.task(&f.project, input.clone()).await;
    assert!(
        repo::complete_task_failed(f.db.pool(), &failed, "执行中断", "REQUEST_NOT_SENT")
            .await
            .unwrap()
    );
    f.track(&failed).await;
    let first = f.workspace().await;
    assert_eq!(first["tasks"][0]["id"], failed);
    assert_eq!(first["tasks"][0]["clientContext"]["shotId"], shot["id"]);
    assert_eq!(first["tasks"][0]["clientContext"]["artifactType"], "storyboard");
    assert_eq!(first["tasks"][0]["outcome"]["phase"], "failed");
    assert!(first["shotArtifacts"].as_array().unwrap().is_empty());
    assert_ne!(first["workflows"][0]["steps"][2]["status"], "failed");
    f.image("rain").await;
    let id = f.task(&f.project, input).await;
    f.complete(&id,json!({"mode":"image","outputs":[{"image":{"url":"https://local/api/resources/rain/file?download=1"}}]})).await;
    f.track(&id).await;
    let rev = f.revision().await;
    f.track(&id).await;
    assert_eq!(f.revision().await, rev);
    let workspace = f.workspace().await;
    let artifacts = workspace["shotArtifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0]["taskId"], id);
    assert_eq!(artifacts[0]["resourceId"], "rain");
    assert_eq!(artifacts[0]["status"], "ready");
    assert_eq!(artifacts[0]["selected"], true);
    assert_eq!(artifacts[0]["revisionId"], shot["currentRevisionId"]);
    assert_eq!(artifacts[0]["metadataJson"], "{\"angle\":\"俯拍\"}");
    assert_eq!(workspace["workflows"][0]["steps"][2]["status"], "running");
    let detail = f.api(Method::GET, "", Value::Null).await;
    assert_eq!(detail["assets"].as_array().unwrap().len(), 1);
    assert_eq!(detail["assets"][0]["mediaType"], "image");
    assert_eq!(detail["assets"][0]["storageKey"], "resource:rain");
    assert_eq!(detail["assets"][0]["versionCount"], 1);
    f.revise(&shot).await;
    let after = f.workspace().await;
    assert_eq!(after["shotArtifacts"][0]["status"], "stale");
    assert_eq!(after["workflows"][0]["steps"][3]["status"], "pending");
}

#[tokio::test]
async fn a_completed_original_is_reconciled_after_interruption_without_superseding_the_new_shot() {
    let f = Fixture::new().await;
    let flow = f.create().await;
    let shot = f.shot().await;
    let input = json!({"mode":"image","metadata":{"workflowStepId":key(&flow,3),"domainProjectId":f.project,
      "unitId":f.unit,"shotId":shot["id"],"shotRevisionId":shot["currentRevisionId"],"artifactType":"action_board"}});
    let original = f.task(&f.project, input).await;
    f.image("late-image").await;
    f.revise(&shot).await;
    f.complete(&original, json!({"images":[{"resourceId":"late-image"}]}))
        .await;
    // Worker 在任务成功后停止，读取章节可补全登记，但不能选中旧版本产物。
    let before = f.revision().await;
    let workspace = f.workspace().await;
    let artifact = &workspace["shotArtifacts"][0];
    assert_eq!(artifact["taskId"], original);
    assert_eq!(artifact["revisionId"], shot["currentRevisionId"]);
    assert_eq!(artifact["status"], "stale");
    assert_eq!(artifact["selected"], false);
    assert_eq!(workspace["workflows"][0]["steps"][3]["status"], "pending");
    let after = f.revision().await;
    assert!(after > before);
    assert_eq!(f.workspace().await["shotArtifacts"].as_array().unwrap().len(), 1);
    assert_eq!(f.revision().await, after);
    assert_eq!(
        repo::list_tasks(f.db.pool(), &f.owner, None, false, 100)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn canvas_assignment_is_read_only_until_confirmed_and_rejects_retargeting() {
    let f = Fixture::new().await;
    let shot = f.shot().await;
    f.canvas("canvas-a", "").await;
    let path = "/canvases/canvas-a/production-context";
    let query = format!(
        "{path}?unitId={}&shotId={}&stepKey=storyboard",
        f.unit,
        shot["id"].as_str().unwrap()
    );
    let before = f.revision().await;
    let proposed = f.api(Method::GET, &query, Value::Null).await;
    assert_eq!(proposed["context"]["linked"], false);
    assert_eq!(proposed["context"]["workflowAvailable"], false);
    assert_eq!(f.revision().await, before);
    let task = f.task("canvas-a", json!({})).await;
    let mut req = json!({"unitId":f.unit,"shotId":shot["id"],"shotRevisionId":shot["currentRevisionId"],"stepKey":"storyboard","taskId":task});
    assert_eq!(
        f.call(Method::POST, path, req.clone()).await.1["reason"],
        "production_output_not_ready"
    );
    f.image("first").await;
    f.image("second").await;
    f.complete(
        &task,
        json!({"images":[{"storageKey":"resource:first"},{"storageKey":"resource:second"}]}),
    )
    .await;
    assert_eq!(
        f.call(Method::POST, path, req.clone()).await.1["reason"],
        "production_output_selection_required"
    );
    req["resourceId"] = json!("second");
    let mut stale = req.clone();
    stale["shotRevisionId"] = json!("stale");
    assert_eq!(
        f.call(Method::POST, path, stale).await.1["reason"],
        "production_revision_conflict"
    );
    assert_eq!(f.revision().await, before);
    let assigned = f.api(Method::POST, path, req.clone()).await;
    assert_eq!(assigned["resourceId"], "second");
    assert_eq!(assigned["context"]["linked"], true);
    assert_eq!(assigned["context"]["workflowAvailable"], true);
    assert_eq!(assigned["step"]["id"], assigned["context"]["workflowStepId"]);
    let linked = f.revision().await;
    assert_eq!(f.api(Method::POST, path, req.clone()).await, assigned);
    assert_eq!(f.revision().await, linked);
    req["resourceId"] = json!("first");
    assert_eq!(
        f.call(Method::POST, path, req).await.1["reason"],
        "production_task_already_linked"
    );
    let workspace = f.workspace().await;
    assert_eq!(workspace["tasks"][0]["id"], task);
    assert_eq!(workspace["tasks"][0]["clientContext"]["shotId"], shot["id"]);
    assert_eq!(
        workspace["tasks"][0]["clientContext"]["workflowStepId"],
        assigned["step"]["id"]
    );
    assert_eq!(workspace["tasks"][0]["inputJson"], "{}");
    assert_eq!(workspace["shotArtifacts"][0]["resourceId"], "second");
    assert_eq!(
        repo::list_tasks(f.db.pool(), &f.owner, None, false, 100)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn project_scope_is_checked_at_enqueue_and_on_each_manual_registration() {
    let f = Fixture::new().await;
    let wf = f.create().await;
    let shot = f.shot().await;
    let other = repo::create_production_project(
        f.db.pool(),
        &f.owner,
        repo::CreateProjectInput {
            name: "第二幕".into(),
            ..Default::default()
        },
        "",
        "",
    )
    .await
    .unwrap()
    .id;
    let step = key(&wf, 2);
    let input = json!({"mode":"image","metadata":{"workflowStepId":step,"domainProjectId":f.project,"unitId":f.unit,"shotId":shot["id"],
        "shotRevisionId":shot["currentRevisionId"],"artifactType":"storyboard"}});
    let (code, _) = support::request(
        &f.app,
        Method::POST,
        "/api/tasks",
        "",
        Some(json!({"type":"canvas_image","projectId":other,"input":input})),
    )
    .await;
    assert!(matches!(
        code,
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
    ));
    assert!(
        repo::list_tasks(f.db.pool(), &f.owner, None, false, 100)
            .await
            .unwrap()
            .is_empty()
    );
    let id = f.task(&other, json!({})).await;
    f.image("unrelated").await;
    f.image("owned").await;
    f.complete(&id, json!({"outputs":[{"resourceId":"owned","kind":"image"}]}))
        .await;
    let path = format!("/workflow-steps/{step}/task-output");
    let mut registration = json!({"taskId":id,"shotId":shot["id"],"unitId":f.unit,"resourceId":"owned","mediaType":"image"});
    assert_eq!(
        f.call(Method::POST, &path, registration.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    let actual = f.task(&f.project, json!({})).await;
    f.complete(
        &actual,
        json!({"outputs":[{"resourceId":"owned","kind":"image"}]}),
    )
    .await;
    registration["taskId"] = json!(actual);
    registration["resourceId"] = json!("unrelated");
    assert_eq!(
        f.call(Method::POST, &path, registration.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(
        f.workspace().await["shotArtifacts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    registration["resourceId"] = json!("owned");
    let ok = f.api(Method::POST, &path, registration).await;
    assert_eq!(ok["step"]["status"], "running");
    let mut conn = f.db.pool().acquire().await.unwrap();
    assert!(
        workflow::read_in(&mut conn, "foreign", &f.project, None)
            .await
            .is_err()
    );
}
