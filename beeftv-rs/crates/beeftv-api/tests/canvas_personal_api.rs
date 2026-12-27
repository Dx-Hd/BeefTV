#[allow(dead_code)]
mod support;
#[path = "canvas_personal_api/delta.rs"]
mod delta;
#[path = "canvas_personal_api/batches.rs"]
mod batches;
use axum::{
    Router,
    http::{Method, StatusCode},
};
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
use serde_json::{Value, json};

struct Fixture {
    db: Database,
    app: Router,
    owner: String,
    project: String,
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
        }
    }
    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        support::request(
            &self.app,
            method,
            &format!("/api{path}"),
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

    async fn canvas(&self, id: &str, body: Value) -> Value {
        self.api(
            Method::PUT,
            &format!("/canvas-projects/{id}"),
            json!({"project":body}),
        )
        .await["project"]
            .clone()
    }

    async fn history(&self, id: &str) -> Value {
        self.api(
            Method::GET,
            &format!("/canvas-projects/{id}/history"),
            Value::Null,
        )
        .await
    }

    async fn resource(&self, user: &str, id: &str) {
        repo::create_resource(
            self.db.pool(),
            user,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: "image".into(),
                provider: "local".into(),
                object_key: id.into(),
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: 18,
                width: 32,
                height: 24,
                duration_ms: 0,
                etag: String::new(),
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn canvas_page_counts_after_filtering_and_restricts_preview_fields() {
    let f = Fixture::new().await;
    for (id, name, n) in [
        ("a", "Clip B", 2),
        ("b", "Clip A", 4),
        ("c", "Clip C", 1),
        ("z", "unrelated", 5),
    ] {
        let mut nodes = vec![json!({"type":"text","metadata":{"prompt":"private"}}); n - 1];
        nodes.push(json!({"id":"frame","type":"image","position":{"x":23,"y":2},
            "metadata":{"prompt":"private","content":"data:image/png;base64,hidden","storageKey":"resource:sample"}}));
        f.canvas(
            id,
            json!({"title":name,"projectId":f.project,"nodes":nodes}),
        )
        .await;
    }
    f.canvas("ind", json!({"title":"Clip independent","nodes":[]}))
        .await;
    repo::create_canvas_project(
        f.db.pool(),
        "foreign",
        Some("unowned".into()),
        "Clip secret".into(),
        "{}".into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    let path = format!(
        "/canvas-projects?projectId={}&q=clIP&sort=name&pageSize=2&page=",
        f.project
    );
    let one = f.api(Method::GET, &format!("{path}1"), Value::Null).await;
    assert_eq!(one["total"], 3);
    assert_eq!(one["hasMore"], true);
    assert_eq!(one["projects"][0]["id"], "b");
    assert_eq!(one["projects"][0]["nodeCount"], 4);
    assert_eq!(one["projects"][0]["workspaceProjectId"], f.project);
    assert_eq!(
        one["projects"][0]["previewNodes"],
        json!([{"id":"frame","type":"image","position":{"x":0,"y":0},"metadata":{"storageKey":"resource:sample"}}])
    );
    let two = f.api(Method::GET, &format!("{path}2"), Value::Null).await;
    assert_eq!(two["page"], 2);
    assert_eq!(two["projects"].as_array().unwrap().len(), 1);
    assert_eq!(two["projects"][0]["id"], "c");
    assert_eq!(two["hasMore"], false);
    let empty = f.api(Method::GET, &format!("{path}3"), Value::Null).await;
    assert_eq!(empty["projects"], json!([]));
    assert_eq!(empty["total"], 3);
    let independent = f
        .api(
            Method::GET,
            "/canvas-projects?page=1&projectId=independent",
            Value::Null,
        )
        .await;
    assert_eq!(independent["total"], 1);
    assert_eq!(independent["projects"][0]["id"], "ind");
    let all = f
        .api(
            Method::GET,
            "/canvas-projects?page=1&projectId=all&sort=nodes&pageSize=100",
            Value::Null,
        )
        .await;
    assert_eq!(all["total"], 5);
    assert_eq!(all["pageSize"], 50);
    assert_eq!(all["projects"][0]["id"], "z");
    assert_eq!(
        f.call(Method::GET, "/canvas-projects?page=1000001", Value::Null)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn drawing_retries_and_deletion_are_scoped_to_owner_and_canvas() {
    let f = Fixture::new().await;
    for id in ["first", "next"] {
        f.canvas(id, json!({})).await;
    }
    f.resource(&f.owner, "ready").await;
    f.resource("foreign", "hidden").await;
    repo::create_canvas_project(
        f.db.pool(),
        "foreign",
        Some("unowned".into()),
        "X".into(),
        "{}".into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    let path = "/canvas-projects/first/drawings/d1";
    let second = "/canvas-projects/next/drawings/d1";
    let render = json!({"resourceId":"ready","storageKey":"resource:ready","pageId":"main","background":"white",
        "width":32,"height":24,"mimeType":"image/png"});
    let body = json!({"drawing":{"drawingId":"d1","revision":0,"engine":"excalidraw","pageCount":1,"shapeCount":1,
        "snapshot":{"elements":[{"type":"line","id":"shape"}]},"render":render,"previewResourceId":"ready"}});
    assert_eq!(
        f.call(Method::PUT, path, json!({"drawing":{}})).await.0,
        StatusCode::PRECONDITION_REQUIRED
    );
    assert_eq!(
        f.call(
            Method::PUT,
            path,
            json!({"drawing":{"drawingId":"d2","revision":0}})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        f.call(
            Method::PUT,
            path,
            json!({"drawing":{"revision":0,"previewResourceId":"hidden"}})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        f.call(
            Method::PUT,
            "/canvas-projects/unowned/drawings/d1",
            body.clone()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let created = f.api(Method::PUT, path, body.clone()).await;
    assert_eq!(created["drawing"]["revision"], 1);
    assert_eq!(created["drawing"]["snapshot"], body["drawing"]["snapshot"]);
    assert_eq!(f.api(Method::PUT, path, body.clone()).await, created);
    assert_eq!(
        f.call(Method::PUT, path, json!({"drawing":{"revision":0}}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.call(Method::GET, second, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    f.api(Method::PUT, second, json!({"drawing":{"revision":0}}))
        .await;
    let updated = f
        .api(
            Method::PUT,
            path,
            json!({"drawing":{"revision":1,"snapshot":{"elements":[]}}}),
        )
        .await;
    assert_eq!(updated["drawing"]["render"], render);
    assert_eq!(updated["drawing"]["revision"], 2);
    assert_eq!(f.api(Method::GET, path, Value::Null).await, updated);
    let summary = f
        .api(Method::GET, "/canvas-projects/first/drawings", Value::Null)
        .await;
    assert_eq!(summary["drawings"][0]["drawingId"], "d1");
    assert!(summary["drawings"][0].get("snapshot").is_none());
    for _ in 0..2 {
        assert_eq!(f.api(Method::DELETE, path, Value::Null).await["id"], "d1");
    }
    assert_eq!(
        f.call(Method::GET, path, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.api(Method::GET, "/canvas-projects/first/drawings", Value::Null)
            .await["drawings"],
        json!([])
    );
    let (status, err) = f.call(Method::PUT, path, body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["reason"], "failed_precondition");
    assert_eq!(
        f.api(Method::GET, second, Value::Null).await["drawing"]["revision"],
        1
    );
    f.api(Method::DELETE, "/canvas-projects/next", Value::Null)
        .await;
    f.canvas("next", json!({})).await;
    assert_eq!(
        f.call(Method::PUT, second, json!({"drawing":{"revision":0}}))
            .await
            .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn history_keeps_pre_edit_document_and_restores_with_revision_guard() {
    let f = Fixture::new().await;
    let doc = json!({"title":"旧版","nodes":[{"id":"n1","metadata":{"id":"nested"}},{"id":"n2"}],
        "connections":[{"from":"n1","to":"n2"}],"viewport":{"x":1}});
    f.canvas("c", doc.clone()).await;
    let mut moved = doc;
    moved["revision"] = json!(1);
    moved["viewport"]["x"] = json!(2);
    moved["remoteContentHash"] = json!("changed");
    let before = f.canvas("c", moved).await;
    assert_eq!(f.history("c").await["snapshots"], json!([]));
    f.api(
        Method::POST,
        "/ops/canvas.document.commit",
        json!({"params":{"canvasId":"c","expectedRevision":2,
        "document":{"title":"新版","nodes":[{"id":"n3"}]}}}),
    )
    .await;
    let history = f.history("c").await;
    let previous = &history["snapshots"][0];
    assert_eq!(previous["revision"], 2);
    assert_eq!(previous["title"], "旧版");
    assert_eq!(previous["nodeCount"], 2);
    assert_eq!(previous["connectionCount"], 1);
    assert_eq!(previous["contentUpdatedAt"], before["updatedAt"]);
    let path = format!(
        "/canvas-projects/c/history/{}",
        previous["id"].as_str().unwrap()
    );
    let snapshot = f.api(Method::GET, &path, Value::Null).await;
    assert_eq!(snapshot["project"]["viewport"]["x"], 2);
    let latest = f.api(Method::GET, "/canvas-projects/c", Value::Null).await;
    assert_eq!(latest["project"]["viewport"]["x"], 2);
    assert_eq!(latest["project"]["connections"][0]["from"], "n1");
    f.api(
        Method::POST,
        "/ops/canvas.node.update",
        json!({"params":{
        "canvasId":"c","expectedRevision":3,"nodeId":"n3","patch":{"title":"内容已改"}}}),
    )
    .await;
    assert_eq!(
        f.history("c").await["snapshots"].as_array().unwrap().len(),
        1
    );
    let restore = format!("{path}/restore");
    assert_eq!(
        f.call(Method::POST, &restore, json!({"revision":3}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let restored = f.api(Method::POST, &restore, json!({"revision":4})).await;
    assert_eq!(restored["project"]["title"], "旧版");
    assert_eq!(restored["project"]["revision"], 5);
    assert_eq!(f.history("c").await["snapshots"][0]["revision"], 4);
    assert_eq!(
        f.history("c").await["snapshots"][0]["reason"],
        "before_restore"
    );
    assert_eq!(
        f.call(Method::GET, "/canvas-projects/no-such/history", Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn folder_removal_and_each_node_operation_capture_previous_state() {
    let f = Fixture::new().await;
    let folder = repo::create_library_folder(
        f.db.pool(),
        &f.owner,
        "canvas",
        "分镜".into(),
        String::new(),
        0,
    )
    .await
    .unwrap();
    f.canvas("folder", json!({"folderId":folder.id})).await;
    repo::delete_library_folder(f.db.pool(), &f.owner, "canvas", &folder.id)
        .await
        .unwrap();
    let history = f.history("folder").await;
    assert_eq!(history["snapshots"][0]["revision"], 1);
    assert_eq!(history["currentRevision"], 2);
    let latest = f
        .api(Method::GET, "/canvas-projects/folder", Value::Null)
        .await;
    assert!(latest["project"].get("folderId").is_none());
    for op in ["create", "update", "delete"] {
        f.canvas(op, json!({"nodes":[{"id":"existing"}]})).await;
        let path = format!("/ops/canvas.node.{op}");
        let mut params = json!({"canvasId":op,"expectedRevision":1});
        if op == "create" {
            params["node"] = json!({"id":"another","type":"text"});
        } else {
            params["nodeId"] = json!("existing");
            if op == "update" {
                params["patch"] = json!({"title":"新标题"});
                let mut mixed = params.clone();
                mixed["node"] = json!({"id":"unrelated"});
                let (status, err) = f.call(Method::POST, &path, json!({"params":mixed})).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
                assert_eq!(f.history(op).await["currentRevision"], 1);
            }
        }
        f.api(Method::POST, &path, json!({"params":params})).await;
        let history = f.history(op).await;
        assert_eq!(history["snapshots"][0]["revision"], 1);
        assert_eq!(history["snapshots"][0]["nodeCount"], 1);
        assert_eq!(history["currentRevision"], 2);
    }
}
