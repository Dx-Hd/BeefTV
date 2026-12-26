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
use beeftv_db::{Database, repo, repo_project_assets as records};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use support::request;

const USER: &str = "asset-owner";
const OTHER: &str = "asset-guest";

#[tokio::test]
async fn personal_project_requires_the_right_account_and_rejects_archived_writes() {
    let (app, owner) = support::account_app().await;
    let guest = support::register(&app, "another-artist").await;
    let (status, reply) = request(
        &app,
        Method::POST,
        "/api/projects",
        &owner,
        Some(json!({"name":"创作"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let project = format!("/api/projects/{}", id(&reply["data"]["project"]));
    let assets = format!("{project}/assets");
    let characters = format!("{project}/characters");
    assert_eq!(
        request(&app, Method::GET, &assets, "", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, Method::GET, &assets, &guest, None).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, data) = request(
        &app,
        Method::POST,
        &characters,
        &owner,
        Some(json!({"name":"保留角色"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let detail = request(&app, Method::GET, &project, &owner, None).await.1;
    assert_eq!(detail["data"]["assets"][0], data["data"]["asset"]);
    let (status, response) = request(
        &app,
        Method::PATCH,
        &project,
        &owner,
        Some(json!({"status":"archived"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        request(
            &app,
            Method::POST,
            &characters,
            &owner,
            Some(json!({"name":"不应新增"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&app, Method::GET, &assets, &owner, None).await.1["data"]["assets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (team, member) = support::team_app().await;
    assert_eq!(
        request(&team, Method::GET, &assets, &member, None).await.0,
        StatusCode::UNAUTHORIZED
    );
}

struct Case {
    db: Database,
    app: Router,
    project: String,
    other: String,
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
    build_router(AppState {
        db: db.clone(),
        workspace_id: owner.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent: AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.into(), None)),
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    })
}

fn id(v: &Value) -> String {
    v["id"]
        .as_str()
        .unwrap_or_else(|| panic!("缺少 ID {v}"))
        .to_owned()
}

impl Case {
    async fn new() -> Self {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let make = |name: &str| {
            repo::create_project(
                db.pool(),
                USER,
                repo::CreateProjectInput {
                    name: name.into(),
                    ..Default::default()
                },
            )
        };
        let project = make("拍摄").await.unwrap().id;
        let other = make("对照").await.unwrap().id;
        Self {
            app: app(&db, USER),
            db,
            project,
            other,
        }
    }
    fn path(&self, relative: &str) -> String {
        if relative.starts_with("/api/") {
            return relative.into();
        }
        format!("/api/projects/{}{relative}", self.project)
    }
    async fn send(&self, method: Method, path: &str, body: Value, status: StatusCode) -> Value {
        let (actual, result) = request(
            &self.app,
            method,
            &self.path(path),
            "",
            (!body.is_null()).then_some(body),
        )
        .await;
        assert_eq!(actual, status, "{path} {result}");
        assert_eq!(
            result["code"] == 0,
            status == StatusCode::OK,
            "{path}: {result}"
        );
        result["data"].clone()
    }
    async fn ok(&self, method: Method, path: &str, body: Value) -> Value {
        self.send(method, path, body, StatusCode::OK).await
    }
    async fn read(&self, path: &str) -> Value {
        self.ok(Method::GET, path, Value::Null).await
    }
    async fn revision(&self) -> i64 {
        repo::get_project(self.db.pool(), USER, &self.project)
            .await
            .unwrap()
            .unwrap()
            .revision
    }
    async fn resource(&self, owner: &str, kind: &str) -> String {
        let mime = if kind == "audio" {
            "audio/wav"
        } else {
            "image/png"
        };
        repo::create_resource(
            self.db.pool(),
            owner,
            repo::CreateResourceInput {
                id: None,
                kind: kind.into(),
                provider: "local".into(),
                object_key: format!("{owner}/{kind}"),
                public_url: String::new(),
                mime_type: mime.into(),
                size: 128,
                width: 1,
                height: 1,
                duration_ms: 500,
                etag: String::new(),
            },
        )
        .await
        .unwrap()
        .id
    }
    async fn chapter(&self, project: &str) -> String {
        repo::create_project_unit(
            self.db.pool(),
            USER,
            project,
            repo::CreateProjectUnitInput {
                title: "第1集".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
    }
    async fn extraction(&self, chapter: &str) -> String {
        let input =
            json!({"metadata":{"chapterId":chapter,"operation":"chapter_character_breakdown"}});
        let task = repo::create_task(
            self.db.pool(),
            USER,
            repo::CreateTaskInput {
                project_id: self.project.clone(),
                task_type: "text".into(),
                client_operation_id: None,
                prompt: "角色提取".into(),
                operation: "chapter_character_breakdown".into(),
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
            repo::complete_task_succeeded(self.db.pool(), &task.id, r#"{"text":"角色资料"}"#, "")
                .await
                .unwrap()
        );
        task.id
    }
}

#[tokio::test]
async fn folders_are_project_scoped_and_versions_are_serialized() {
    let f = Case::new().await;
    let root = id(&f
        .ok(
            Method::POST,
            "/asset-folders",
            json!({"name":"角色","style":"paper","theme":"pearl"}),
        )
        .await["folder"]);
    let child = id(&f
        .ok(
            Method::POST,
            "/asset-folders",
            json!({"name":"特写","parentId":root}),
        )
        .await["folder"]);
    let path = format!("/asset-folders/{root}");
    f.send(
        Method::PATCH,
        &path,
        json!({"parentId":child}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    f.send(
        Method::POST,
        "/asset-folders",
        json!({"name":" 角色 "}),
        StatusCode::CONFLICT,
    )
    .await;
    f.send(Method::DELETE, &path, Value::Null, StatusCode::CONFLICT)
        .await;
    let image = f.resource(USER, "image").await;
    let foreign = f.resource(OTHER, "image").await;
    f.send(
        Method::POST,
        "/assets",
        json!({"assetId":foreign}),
        StatusCode::NOT_FOUND,
    )
    .await;
    let another = format!("/api/projects/{}/assets", f.other);
    f.send(
        Method::POST,
        &another,
        json!({"assetId":image,"folderId":child}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        repo::get_asset(f.db.pool(), USER, &image)
            .await
            .unwrap()
            .is_none()
    );
    let link = json!({"assetId":image,"category":"prop","title":"竹伞","folderId":child,"source":"canvas"});
    let revision = f.revision().await;
    let (first, replay) = tokio::join!(
        f.ok(Method::POST, "/assets", link.clone()),
        f.ok(Method::POST, "/assets", link)
    );
    assert_eq!(first, replay);
    assert_eq!(f.revision().await, revision + 1);
    let linked = &first["asset"];
    assert_eq!(linked["versionCount"], 1);
    assert_eq!(linked["source"], "canvas");
    assert_eq!(linked["storageKey"], format!("resource:{image}"));
    let list = f
        .read(&format!(
            "/assets?page=1&pageSize=120&folderId={child}&category=prop&mediaType=image"
        ))
        .await;
    assert_eq!(list["pageSize"], 80);
    assert_eq!(list["categoryCounts"]["prop"], 1);
    assert_eq!(list["folderCounts"][&child], 1);
    assert_eq!(list["assets"][0], *linked);
    assert_eq!(f.read("/assets?page=1&folderId=").await["total"], 0);
    f.send(
        Method::DELETE,
        &format!("/asset-folders/{child}"),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;
    let item = format!("/assets/{image}");
    f.send(
        Method::POST,
        &format!("{another}/{image}/versions"),
        json!({}),
        StatusCode::NOT_FOUND,
    )
    .await;
    f.send(
        Method::PATCH,
        &item,
        json!({"folderId":"","category":"other"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    f.ok(Method::PATCH, &item, json!({"folderId":""})).await;
    f.ok(Method::PATCH, &item, json!({"category":"material"}))
        .await;
    f.ok(
        Method::DELETE,
        &format!("/asset-folders/{child}"),
        Value::Null,
    )
    .await;
    f.ok(Method::DELETE, &path, Value::Null).await;
    let versions = format!("{item}/versions");
    f.send(
        Method::POST,
        &versions,
        json!({"definitionJson":"broken"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let (one, two) = tokio::join!(
        f.ok(Method::POST, &versions, json!({"note":"说明"})),
        f.ok(Method::POST, &versions, json!({"prompt":"提示词"}))
    );
    let mut numbers = [
        one["version"]["version"].as_i64().unwrap(),
        two["version"]["version"].as_i64().unwrap(),
    ];
    numbers.sort();
    assert_eq!(numbers, [2, 3]);
    assert_eq!(
        f.read("/assets?status=draft").await["assets"][0]["versionCount"],
        3
    );
    let other = app(&f.db, OTHER);
    assert_eq!(
        request(&other, Method::GET, &f.path("/assets"), "", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&other, Method::DELETE, &f.path(&item), "", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    f.ok(Method::DELETE, &item, Value::Null).await;
    assert_eq!(f.read("/assets").await["assets"], json!([]));
    assert!(
        repo::get_asset(f.db.pool(), USER, &image)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn candidates_apply_once_then_confirm_explicitly_and_merge_without_overwriting() {
    let f = Case::new().await;
    let chapter = f.chapter(&f.project).await;
    let wrong = f.chapter(&f.other).await;
    let path = "/asset-candidates";
    let task = f.extraction(&chapter).await;
    let origin=f.ok(Method::POST,"/characters",json!({"name":"沈秋","definition":{"costumeNote":"无扣","appearance":"银发","aliases":["阿秋"]}})).await;
    let target = id(&origin["asset"]);
    let candidate = json!({"unitId":chapter,"name":"秋老师","category":"character","details":{
        "role":"教师","appearance":"黑发","clothing":"白衬衫","personality":"稳重","voiceLanguage":"中文","voiceAge":"青年","voiceTimbre":"低沉","aliases":["老师"]}});
    f.send(
        Method::POST,
        path,
        json!({"source":"agent","candidates":[candidate]}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    f.send(Method::POST,path,json!({"source":"agent","candidates":[{"name":"伞","category":"prop"},{"name":"笔","category":"prop","unitId":wrong}]}),StatusCode::NOT_FOUND).await;
    assert_eq!(f.read(path).await["total"], 0);
    let body =
        json!({"source":"chapter_character_extract","sourceTaskId":task,"candidates":[candidate]});
    let rev = f.revision().await;
    let (a, b) = tokio::join!(
        f.ok(Method::POST, path, body.clone()),
        f.ok(Method::POST, path, body.clone())
    );
    assert_eq!(a, b);
    assert_eq!(f.revision().await, rev + 1);
    let mut changed = body.clone();
    changed["candidates"][0]["name"] = json!("新名字");
    f.send(Method::POST, path, changed, StatusCode::CONFLICT)
        .await;
    assert_eq!(
        f.read("/assets").await["assets"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        f.read("/asset-candidates?page=1&pageSize=5&status=pending_confirmation")
            .await["total"],
        1
    );
    let confirm = format!("/asset-candidates/{}/confirm", id(&a["candidates"][0]));
    f.send(
        Method::POST,
        &confirm,
        json!({"assetId":"missing"}),
        StatusCode::NOT_FOUND,
    )
    .await;
    let merged = f
        .ok(Method::POST, &confirm, json!({"assetId":target}))
        .await;
    assert_eq!(
        merged["asset"]["character"]["definition"]["appearance"],
        "银发"
    );
    assert_eq!(
        merged["asset"]["character"]["definition"]["clothing"],
        "白衬衫"
    );
    assert_eq!(
        merged["asset"]["character"]["definition"]["costumeNote"],
        "无扣"
    );
    assert_eq!(
        merged["asset"]["character"]["definition"]["aliases"],
        json!(["阿秋", "老师", "秋老师"])
    );
    f.send(Method::POST, &confirm, json!({}), StatusCode::CONFLICT)
        .await;
    assert_eq!(f.ok(Method::POST, path, body).await, a);
    assert_eq!(
        f.read("/asset-candidates?status=confirmed").await["candidates"][0]["resolvedAssetId"],
        target
    );
    let props=f.ok(Method::POST,path,json!({"source":"agent","candidates":[{"name":"黑伞","category":"prop","details":{"aliases":["雨伞"]}},{"name":"雨-伞","category":"prop"}]})).await;
    assert_eq!(props["candidates"].as_array().unwrap().len(), 1);
    let confirm = format!("/asset-candidates/{}/confirm", id(&props["candidates"][0]));
    let one = f.ok(Method::POST, &confirm, json!({})).await;
    assert_eq!(one["asset"]["versionCount"], 1);
    assert_eq!(one["asset"]["title"], "黑伞");
    let mut tx = f.db.pool().begin().await.unwrap();
    let info = records::detail_in(&mut tx, USER, &f.project).await.unwrap();
    assert_eq!(info["assets"].as_array().unwrap().len(), 2);
    assert_eq!(info["assetCandidates"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn generated_turnaround_is_bound_atomically_to_its_original_character() {
    let f = Case::new().await;
    let current = f
        .ok(Method::POST, "/characters", json!({"name":"江南"}))
        .await;
    let id = id(&current["asset"]);
    let path = format!("/characters/{id}");
    let input = json!({"mode":"image","metadata":{"operation":"character_turnaround","characterAssetId":id,
        "resolvedCharacterVersions":[{"assetId":id,"versionId":current["character"]["versionId"]}]}});
    let pool = f.db.pool();
    let mut tx = pool.begin().await.unwrap();
    records::validate_turnaround(&mut tx, USER, &f.project, &input, "canvas_image")
        .await
        .unwrap();
    assert!(
        records::validate_turnaround(&mut tx, OTHER, &f.project, &input, "canvas_image")
            .await
            .is_err()
    );
    assert!(
        records::validate_turnaround(&mut tx, USER, &f.other, &input, "canvas_image")
            .await
            .is_err()
    );
    assert!(
        records::validate_turnaround(&mut tx, USER, &f.project, &input, "canvas_audio")
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    let make = |kind: &str| {
        repo::create_task(
            pool,
            USER,
            repo::CreateTaskInput {
                project_id: f.project.clone(),
                task_type: kind.into(),
                client_operation_id: None,
                prompt: "三面图".into(),
                operation: "image".into(),
                provider: String::new(),
                model: String::new(),
                input_json: input.to_string(),
            },
        )
    };
    assert!(make("canvas_audio").await.is_err());
    let task = make("canvas_image").await.unwrap();
    assert_eq!(
        repo::claim_next_queued_task(pool)
            .await
            .unwrap()
            .unwrap()
            .id,
        task.id
    );
    let stale = make("canvas_image").await.unwrap();
    let ready = f.resource(USER, "image").await;
    let private = f.resource(OTHER, "image").await;
    let audio = f.resource(USER, "audio").await;
    let rev = f.revision().await;
    for bad in [
        json!({"images":[]}),
        json!({"images":[{"resourceId":private}]}),
        json!({"images":[{"resourceId":audio}]}),
        json!({"images":[{"resourceId":ready,"storageKey":format!("resource:{private}")}]}),
    ] {
        assert!(
            repo::complete_task_succeeded(pool, &task.id, &bad.to_string(), "")
                .await
                .is_err()
        );
        assert_eq!(
            repo::get_task(pool, USER, &task.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "running"
        );
        assert_eq!(f.read(&path).await, current);
        assert_eq!(f.revision().await, rev);
    }
    let output = json!({"mode":"image","images":[{"storageKey":format!("resource:{ready}")}],
        "outputs":[{"resourceId":ready,"kind":"image"}]})
    .to_string();
    assert!(
        repo::complete_task_succeeded(pool, &task.id, &output, "")
            .await
            .unwrap()
    );
    assert!(
        !repo::complete_task_succeeded(pool, &task.id, &output, "")
            .await
            .unwrap()
    );
    let mut tx = pool.begin().await.unwrap();
    records::finalize_turnaround(&mut tx, &task.id, &output)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let final_card = f.read(&path).await;
    assert_eq!(final_card["character"]["version"], 2);
    assert_eq!(final_card["character"]["visualStatus"], "ready");
    assert_eq!(
        final_card["asset"]["usages"],
        json!(["primary", "turnaround_sheet"])
    );
    assert_eq!(f.revision().await, rev + 1);
    assert!(make("canvas_image").await.is_err());
    assert_eq!(
        repo::claim_next_queued_task(pool)
            .await
            .unwrap()
            .unwrap()
            .id,
        stale.id
    );
    assert!(
        repo::complete_task_succeeded(pool, &stale.id, &output, "")
            .await
            .is_err()
    );
    assert_eq!(f.read(&path).await, final_card);
}

#[tokio::test]
async fn pinned_visual_and_voice_versions_remain_available_and_foreign_updates_roll_back() {
    let f = Case::new().await;
    let character = f
        .ok(Method::POST, "/characters", json!({"name":"小林"}))
        .await;
    let asset = id(&character["asset"]);
    let path = format!("/characters/{asset}");
    let images = format!("{path}/representations");
    let voice = format!("{path}/voice");
    let image = f.resource(USER, "image").await;
    let sample = f.resource(USER, "audio").await;
    let other = f.resource(OTHER, "image").await;
    let bad = json!({"representations":[{"role":"front","resourceId":image},{"role":"side","resourceId":other}]});
    let rev = f.revision().await;
    f.send(Method::PUT, &images, bad, StatusCode::NOT_FOUND)
        .await;
    assert_eq!(f.read(&path).await, character);
    assert_eq!(f.revision().await, rev);
    let updated=f.ok(Method::PUT,&images,json!({"representations":[{"role":"turnaround_sheet","resourceId":image,"metadata":{"angle":"全身"}}]})).await;
    assert_eq!(updated["character"]["visualStatus"], "ready");
    let profiles = f.read("/api/voice-profiles").await;
    assert_eq!(profiles["profiles"].as_array().unwrap().len(), 13);
    assert_eq!(f.read("/api/voice-profiles").await, profiles);
    let preset = id(&profiles["profiles"][0]);
    f.ok(
        Method::PUT,
        &voice,
        json!({"voiceProfileId":preset,"instructions":"轻声"}),
    )
    .await;
    let next = f
        .ok(
            Method::PATCH,
            &path,
            json!({"name":"林姐","definition":{"age":23}}),
        )
        .await;
    assert_eq!(next["character"]["voice"]["instructions"], "轻声");
    assert_eq!(next["character"]["representations"][0]["resourceId"], image);
    f.send(
        Method::PUT,
        &voice,
        json!({"sampleResourceId":other}),
        StatusCode::NOT_FOUND,
    )
    .await;
    let bound = f
        .ok(
            Method::PUT,
            &voice,
            json!({"sampleResourceId":sample,"voiceName":"小林样音","instructions":"慢速"}),
        )
        .await;
    assert_eq!(
        bound["character"]["voice"]["profile"]["sampleResourceId"],
        sample
    );
    let version = bound["character"]["versionId"].as_str().unwrap();
    let cleared = f.ok(Method::DELETE, &voice, Value::Null).await;
    assert_eq!(cleared["character"]["voiceStatus"], "missing");
    let pinned = f.read(&format!("{path}?versionId={version}")).await;
    assert_eq!(pinned["character"], bound["character"]);
    let old = format!("/api/voice-profiles/{preset}");
    f.send(Method::DELETE, &old, Value::Null, StatusCode::CONFLICT)
        .await;
    let foreign = format!(
        "/api/projects/{}/characters/{asset}?versionId={version}",
        f.other
    );
    f.send(Method::GET, &foreign, Value::Null, StatusCode::NOT_FOUND)
        .await;
    let mut tx = f.db.pool().begin().await.unwrap();
    let historical = records::referenced_version_in(&mut tx, USER, &f.project, &asset, version)
        .await
        .unwrap();
    assert_eq!(historical["representations"][0]["resourceId"], image);
    assert!(
        records::referenced_version_in(&mut tx, USER, &f.other, &asset, version)
            .await
            .is_err()
    );
}
