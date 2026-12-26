#[allow(dead_code)]
mod support;
use axum::{Router, http::Method};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use support::request;

const OWNER: &str = "library-owner";
const OTHER: &str = "other-owner";

struct Library {
    db: Database,
    app: Router,
}
impl Library {
    async fn new() -> Self {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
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
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: OWNER.into(),
            text_replay,
            storage,
            plugin_registry,
            worker,
            agent: AgentRuntime::new(WorkspaceOps::new(db.clone(), OWNER.into(), None)),
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });
        Self { db, app }
    }
    async fn call(&self, method: Method, path: &str, body: Value, expected: u16) -> Value {
        let (status, data) = request(
            &self.app,
            method,
            &format!("/api{path}"),
            "",
            (!body.is_null()).then_some(body),
        )
        .await;
        assert_eq!(status.as_u16(), expected, "{path}: {data}");
        assert_eq!(data["code"] == 0, expected == 200, "{path}: {data}");
        data["data"].clone()
    }
    async fn get(&self, path: &str) -> Value {
        self.call(Method::GET, path, Value::Null, 200).await
    }
    async fn put(&self, id: &str, body: Value, expected: u16) -> Value {
        self.call(
            Method::PUT,
            &format!("/assets/{id}"),
            json!({"asset":body}),
            expected,
        )
        .await
    }
    async fn insert(&self, owner: &str, id: &str, kind: &str, status: &str, payload: Value) {
        repo::upsert_asset(
            self.db.pool(),
            owner,
            id,
            kind.into(),
            "material".into(),
            status.into(),
            format!("测试 {id}"),
            String::new(),
            String::new(),
            payload.to_string(),
        )
        .await
        .unwrap();
    }
    async fn folder(&self, user: &str) -> String {
        repo::create_library_folder(
            self.db.pool(),
            user,
            "asset",
            "文件夹".into(),
            String::new(),
            0,
        )
        .await
        .unwrap()
        .id
    }
    async fn media(&self, user: &str) -> String {
        repo::create_resource(
            self.db.pool(),
            user,
            repo::CreateResourceInput {
                id: None,
                kind: "image".into(),
                provider: "local".into(),
                object_key: format!("{user}/photo.png"),
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: 18,
                width: 2,
                height: 3,
                duration_ms: 0,
                etag: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .id
    }
    async fn project(&self, user: &str, title: &str) -> String {
        repo::create_project(
            self.db.pool(),
            user,
            repo::CreateProjectInput {
                name: title.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
    }
}

#[tokio::test]
async fn summaries_include_every_owned_id_but_no_payload_and_pages_filter_before_limiting() {
    let f = Library::new().await;
    let old = (Utc::now() - Duration::days(40)).to_rfc3339();
    let now = Utc::now().to_rfc3339();
    for i in 0..505 {
        f.insert(
            OWNER,
            &format!("bulk-{i:03}"),
            "text",
            "confirmed",
            json!({"updatedAt":now,"data":{"content":"本地文字"}}),
        )
        .await;
    }
    f.insert(OWNER,"rare-1","image","confirmed",json!({
        "updatedAt":old,"tags":["Manuscript"],"metadata":{"favorite":true,"projectName":" 海边剧 "},
        "source":"生成任务","data":{"dataUrl":"https://example.invalid/photo.png"}
    })).await;
    f.insert(OWNER,"rare-2","audio","draft",json!({
        "updatedAt":old,"metadata":{"favorite":"1","projectIds":["p1"],"generationEffectKey":"effect"}
    })).await;
    f.insert(
        OWNER,
        "script",
        "text",
        "draft",
        json!({"updatedAt":now,"source":"生成任务","metadata":{"favorite":"true"}}),
    )
    .await;
    f.insert(
        OWNER,
        "hidden",
        "entity",
        "confirmed",
        json!({"metadata":{"favorite":true}}),
    )
    .await;
    f.insert(
        OWNER,
        "archived",
        "video",
        "archived",
        json!({"source":"生成任务","metadata":{"favorite":true}}),
    )
    .await;
    f.insert(
        OTHER,
        "foreign",
        "image",
        "confirmed",
        json!({"source":"生成任务","metadata":{"favorite":true}}),
    )
    .await;
    let all = f.get("/assets").await;
    assert_eq!(all["assets"].as_array().unwrap().len(), 510);
    assert!(
        all["assets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("data").is_none()
                && v.get("metadata").is_none()
                && v["id"] != "foreign")
    );
    let middle = f
        .get("/assets?page=2&pageSize=2&favorite=1&status=active")
        .await;
    assert_eq!(middle["total"], 3);
    assert_eq!(middle["hasMore"], false);
    assert_eq!(middle["page"], 2);
    assert_eq!(middle["assets"][0]["id"], "rare-1");
    assert_eq!(
        middle["assets"][0]["coverUrl"],
        "https://example.invalid/photo.png"
    );
    assert_eq!(middle["assets"][0]["data"]["width"], 1);
    let next = f.get("/assets?page=5&pageSize=500&status=active").await;
    assert_eq!(next["pageSize"], 120);
    assert_eq!(next["total"], 508);
    assert_eq!(next["assets"].as_array().unwrap().len(), 28);
    assert_eq!(next["kindCounts"], json!({"text":506,"image":1,"audio":1}));
    assert_eq!(next["categoryCounts"]["material"], 508);
    assert_eq!(next["folderCounts"][""], 508);
    assert_eq!(
        next["projectCounts"],
        json!({"已关联项目":1,"未关联项目":506,"海边剧":1})
    );
    assert_eq!(next["favoriteTotal"], 3);
    assert_eq!(next["recentTotal"], 506);
    assert_eq!(next["generatedTotal"], 2);
    assert_eq!(next["generatedKindCounts"], json!({"image":1,"audio":1}));
    let generated = f
        .get("/assets?generated=true&status=active&pageSize=1")
        .await;
    assert_eq!(generated["total"], 2);
    assert_eq!(generated["page"], 1);
    assert_eq!(generated["hasMore"], true);
    assert_eq!(generated["assets"][0]["id"], "rare-2");
    let label=f.get("/assets?project=%E6%B5%B7%E8%BE%B9%E5%89%A7&q=MANUSCRIPT&kind=image&status=active&favorite=1&generated=1").await;
    assert_eq!(label["total"], 1);
    assert_eq!(label["assets"][0]["id"], "rare-1");
    let recent = f.get("/assets?recent=1&favorite=TRUE&status=active").await;
    assert_eq!(recent["total"], 1);
    assert_eq!(recent["assets"][0]["id"], "script");
    let trash = f.get("/assets?status=archived&page=2&pageSize=1").await;
    assert_eq!(trash["total"], 1);
    assert_eq!(trash["assets"], json!([]));
    assert_eq!(trash["kindCounts"], json!({"video":1}));
    assert_eq!(trash["favoriteTotal"], 3);
    assert_eq!(trash["generatedTotal"], 2);
    for path in [
        "/assets?page=0",
        "/assets?page=-2",
        "/assets?pageSize=oops",
        "/assets?pageSize=0",
    ] {
        f.call(Method::GET, path, Value::Null, 400).await;
    }
}

#[tokio::test]
async fn folder_changes_are_atomic_and_payloads_never_restore_stale_folder_links() {
    let f = Library::new().await;
    let folder = f.folder(OWNER).await;
    let other = f.folder(OTHER).await;
    f.insert(
        OWNER,
        "a",
        "text",
        "confirmed",
        json!({"data":{"content":"文字"}}),
    )
    .await;
    f.insert(
        OWNER,
        "b",
        "text",
        "confirmed",
        json!({"data":{"content":"文字"}}),
    )
    .await;
    f.insert(
        OTHER,
        "private",
        "text",
        "confirmed",
        json!({"data":{"content":"文字"}}),
    )
    .await;
    for body in [
        json!({"assetIds":["a","private"],"folderId":folder}),
        json!({"assetIds":["a"],"folderId":other}),
        json!({"assetIds":["a"],"folderId":"missing"}),
        json!({"assetIds":[],"folderId":folder}),
    ] {
        f.call(Method::PATCH, "/assets/folder", body, 400).await;
    }
    assert_eq!(f.get("/assets?folderId=").await["total"], 2);
    f.call(
        Method::PATCH,
        "/assets/folder",
        json!({"assetIds":["a","a"],"folderId":folder}),
        200,
    )
    .await;
    let page = f.get(&format!("/assets?folderId={folder}")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["folderCounts"][folder.as_str()], 1);
    let root = f
        .get(&format!("/assets?folderId={folder}&uncategorized=1"))
        .await;
    assert_eq!(root["assets"][0]["id"], "b");
    f.call(
        Method::PATCH,
        "/assets/folder",
        json!({"assetIds":["a"],"folderId":""}),
        200,
    )
    .await;
    let batch = f
        .call(
            Method::POST,
            "/assets/batch",
            json!({"ids":["a","private"," a ","missing","b"]}),
            200,
        )
        .await;
    assert_eq!(batch["assets"].as_array().unwrap().len(), 2);
    assert_eq!(batch["assets"][0]["id"], "a");
    assert!(batch["assets"][0].get("folderId").is_none());
    assert_eq!(batch["assets"][1]["data"]["content"], "文字");
    f.call(
        Method::POST,
        "/assets/batch",
        json!({"ids":vec!["a";101]}),
        400,
    )
    .await;
    f.call(Method::POST, "/assets/batch", json!({"ids":[" "]}), 400)
        .await;
}

#[tokio::test]
async fn foreign_media_and_replacing_canvas_inputs_are_rejected_before_any_write() {
    let f = Library::new().await;
    let mine = f.media(OWNER).await;
    let foreign = f.media(OTHER).await;
    let asset = |key: &str| {
        json!({"kind":"image","category":"prop","title":"镜头","status":"confirmed",
        "coverUrl":"","tags":[],"data":{"storageKey":format!("resource:{key}"),"width":2,"height":3,"bytes":18,"mimeType":"image/png"}})
    };
    f.put("my-image", asset(&foreign), 400).await;
    f.put("my-image", asset("missing"), 400).await;
    let mut mixed = asset(&mine);
    mixed["metadata"] = json!({"referenceResourceIds":[mine,foreign]});
    f.put("my-image", mixed, 400).await;
    f.put("my-image", asset(&mine), 200).await;
    let doc = json!({"nodes":[{"id":"ref","type":"image","metadata":{"assetId":"my-image","storageKey":format!("resource:{mine}")}}],"connections":[]});
    repo::create_canvas_project(
        f.db.pool(),
        OWNER,
        None,
        "镜头".into(),
        doc.to_string(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    let mut replacement = asset(&mine);
    replacement["data"]["storageKey"] = json!("");
    replacement["data"]["dataUrl"] = json!("https://example.invalid/remote.png");
    f.put("my-image", replacement.clone(), 409).await;
    f.put("new-image", replacement, 200).await;
    assert_eq!(
        f.get("/assets/my-image").await["asset"]["data"]["storageKey"],
        format!("resource:{mine}")
    );
    f.call(Method::DELETE, "/assets/my-image", Value::Null, 409)
        .await;
    f.call(
        Method::DELETE,
        "/assets/new-image?expectedStatus=archived",
        Value::Null,
        409,
    )
    .await;
    f.call(
        Method::DELETE,
        "/assets/new-image?expectedStatus=draft",
        Value::Null,
        400,
    )
    .await;
    assert_eq!(
        f.call(Method::DELETE, "/assets/new-image", Value::Null, 200)
            .await["id"],
        "new-image"
    );
}

#[tokio::test]
async fn project_summary_has_real_counts_and_verified_project_read_is_not_a_label_search() {
    let f = Library::new().await;
    for n in 0..52 {
        f.project(OWNER, &format!("项目{n}")).await;
    }
    let other = f.project(OTHER, "另一个工作区").await;
    let project = f.project(OWNER, "剧本").await;
    f.insert(
        OWNER,
        "linked",
        "text",
        "confirmed",
        json!({"data":{"content":"关联原文"}}),
    )
    .await;
    f.insert(
        OWNER,
        "label-only",
        "text",
        "confirmed",
        json!({"metadata":{"projectIds":[project]}}),
    )
    .await;
    f.call(
        Method::POST,
        &format!("/projects/{project}/assets"),
        json!({"assetId":"linked"}),
        200,
    )
    .await;
    let unit = f
        .call(
            Method::POST,
            &format!("/projects/{project}/units"),
            json!({"title":"第一集","sourceText":"剧情"}),
            200,
        )
        .await;
    f.call(
        Method::PATCH,
        &format!(
            "/projects/{project}/units/{}",
            unit["unit"]["id"].as_str().unwrap()
        ),
        json!({"status":"completed"}),
        200,
    )
    .await;
    repo::create_canvas_project(
        f.db.pool(),
        OWNER,
        None,
        "开场".into(),
        json!({"nodes":[],"connections":[]}).to_string(),
        project.clone(),
        String::new(),
    )
    .await
    .unwrap();
    let page = f.get("/projects?page=1").await;
    assert_eq!(page["total"], 53);
    assert_eq!(page["pageSize"], 50);
    assert_eq!(page["hasMore"], true);
    let top = &page["projects"][0];
    assert_eq!(top["project"]["id"], project);
    for key in [
        "canvasCount",
        "assetCount",
        "unitCount",
        "completedUnitCount",
    ] {
        assert_eq!(top[key], 1, "{key}: {top}");
    }
    let tail = f.get("/projects?page=2").await;
    assert_eq!(tail["projects"].as_array().unwrap().len(), 3);
    assert_eq!(tail["hasMore"], false);
    assert_eq!(
        f.get("/projects").await["projects"]
            .as_array()
            .unwrap()
            .len(),
        53
    );
    let verified = f.get(&format!("/assets?projectId={project}&page=1")).await;
    assert_eq!(verified["total"], 1);
    assert_eq!(verified["assets"][0]["id"], "linked");
    assert!(verified.get("projectCounts").is_none());
    f.call(
        Method::GET,
        &format!("/assets?projectId={other}"),
        Value::Null,
        404,
    )
    .await;
}
