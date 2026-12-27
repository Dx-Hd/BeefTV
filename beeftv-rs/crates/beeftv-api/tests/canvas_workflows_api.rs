#[path = "canvas_workflows_api/dag.rs"]
mod dag;
#[path = "canvas_workflows_api/pages.rs"]
mod pages;
#[path = "canvas_workflows_api/recipes.rs"]
mod recipes;
#[path = "canvas_workflows_api/upscale.rs"]
mod upscale;
#[path = "canvas_workflows_api/selection.rs"]
mod selection;
mod support;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
    response::Response,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

async fn setup_app() -> (Router, Database, String) {
    let dir = std::env::temp_dir().join(format!("beeftv-wf-api-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

    (router(&db, &ws.id), db, ws.id)
}

fn router(db: &Database, owner: &str) -> Router {
    router_with_limit(db, owner, 1).0
}

fn router_with_limit(
    db: &Database,
    owner: &str,
    limit: usize,
) -> (Router, AppState) {
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
    let plugin_registry = PluginRegistry::with_builtins();
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        limit,
    );
    let ops = WorkspaceOps::new(db.clone(), owner.to_owned(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);

    let state = AppState {
        db: db.clone(),
        workspace_id: owner.to_owned(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    };
    (build_router(state.clone()), state)
}

async fn send_json(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = match body {
        Some(val) => {
            builder = builder.header("content-type", "application/json");
            Body::from(val.to_string())
        }
        None => Body::empty(),
    };
    let resp: Response = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    (status, json)
}

#[tokio::test]
async fn canvas_workflows_operations_and_crud_lifecycle() {
    let (app, _db, _ws_id) = setup_app().await;

    // 1. operations 列表包含选图及全部生成、视频操作
    let (st, ops_body) = send_json(&app, Method::GET, "/api/canvas-workflow-operations", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ops_body["code"], 0);
    let ops = ops_body["data"]["operations"].as_array().unwrap();
    let op_ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
    for expected in [
        "image.select",
        "generate.image",
        "generate.video",
        "generate.audio",
        "generate.text",
        "video.depth",
        "video.trim",
        "video.merge",
    ] {
        assert!(op_ids.contains(&expected), "missing op {expected}");
    }
    for op in ops {
        assert!(op["version"].is_number());
        assert!(op["name"].is_string());
        assert!(op["outputType"].is_string());
        assert!(op["inputs"].is_array());
        assert!(op["fields"].is_array());
    }
    let depth = ops.iter().find(|op| op["id"] == "video.depth").unwrap();
    assert!(depth["unavailableReason"].as_str().unwrap().contains("运行时"));
    let (st, message) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows/validate",
        Some(json!({"definition":{"nodes":[{"id":"depth","mediaType":"video","role":"depth"}]}})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(message["msg"], depth["unavailableReason"]);

    // 2. 初始列表为空数组
    let (st, list_body) = send_json(&app, Method::GET, "/api/canvas-workflows", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_body["code"], 0);
    assert_eq!(list_body["data"]["workflows"], json!([]));

    // 3. validate 静态路由不被 /{id} 吞掉，且支持规范化
    let (st, val_body) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows/validate",
        Some(json!({
            "definition": {
                "nodes": [
                    { "id": "n1", "title": "提示词", "mediaType": "text", "role": "input" },
                    { "id": "n2", "title": "生图", "mediaType": "image", "role": "generation" }
                ],
                "edges": [
                    { "fromNodeId": "n1", "toNodeId": "n2" }
                ]
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(val_body["data"]["valid"], true);
    assert_eq!(val_body["data"]["definition"]["version"], 1);
    assert_eq!(val_body["data"]["definition"]["nodes"][1]["role"], "operation");
    assert_eq!(
        val_body["data"]["definition"]["nodes"][1]["operationId"],
        "generate.image"
    );
    assert_eq!(val_body["data"]["definition"]["edges"][0]["fromPort"], "output");
    assert_eq!(val_body["data"]["definition"]["outputNodeIds"], json!([]));

    // 非法定义返回 400
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows/validate",
        Some(json!({ "definition": { "version": 2, "nodes": [] } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. 创建工作流（revision 1，definition 为 JSON 对象而非字符串）
    let def_v1 = json!({
        "version": 1,
        "nodes": [
            { "id": "n1", "title": "输入文本", "mediaType": "text", "role": "input" },
            { "id": "n2", "title": "生成图片", "mediaType": "image", "role": "operation", "operationId": "generate.image", "operationVersion": 1 }
        ],
        "edges": [{ "fromNodeId": "n1", "toNodeId": "n2", "fromPort": "output", "toPort": "prompt", "order": 0 }],
        "outputNodeIds": ["n2"]
    });
    let (st, created) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows",
        Some(json!({
            "name": "测试工作流",
            "description": "v1 描述",
            "definition": def_v1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wf_id = created["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["data"]["revision"], 1);
    assert!(created["data"]["definition"].is_object());
    assert_eq!(
        created["data"]["definition"]["nodes"].as_array().unwrap().len(),
        2
    );

    // 5. GET 详情与 editor
    let (st, got) = send_json(&app, Method::GET, &format!("/api/canvas-workflows/{wf_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["data"]["name"], "测试工作流");
    assert!(got["data"]["definition"].is_object());

    let (st, editor) = send_json(
        &app,
        Method::GET,
        &format!("/api/canvas-workflows/{wf_id}/editor"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(editor["data"]["workflow"]["id"], wf_id);
    assert_eq!(editor["data"]["operations"], ops_body["data"]["operations"]);

    // 6. PUT 更新 + 乐观锁 409
    let (st, conflict) = send_json(
        &app,
        Method::PUT,
        &format!("/api/canvas-workflows/{wf_id}"),
        Some(json!({
            "name": "冲突更新",
            "description": "",
            "definition": def_v1,
            "expectedRevision": 99
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(conflict["reason"], "CONFLICT");

    let (st, updated) = send_json(
        &app,
        Method::PUT,
        &format!("/api/canvas-workflows/{wf_id}"),
        Some(json!({
            "name": "测试工作流 v2",
            "description": "v2 描述",
            "definition": { "version": 1, "nodes": [], "edges": [], "outputNodeIds": [] },
            "expectedRevision": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["data"]["revision"], 2);
    assert_eq!(updated["data"]["name"], "测试工作流 v2");

    // 按旧版本读取 editor 仍返回 revision 1 快照
    let (st, editor_v1) = send_json(
        &app,
        Method::GET,
        &format!("/api/canvas-workflows/{wf_id}/editor?revision=1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(editor_v1["data"]["workflow"]["revision"], 1);
    assert_eq!(editor_v1["data"]["workflow"]["name"], "测试工作流");

    // 删除后返回 404
    let (st, del) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/canvas-workflows/{wf_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["data"]["id"], wf_id);

    let (st, _) = send_json(&app, Method::GET, &format!("/api/canvas-workflows/{wf_id}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/canvas-workflows/{wf_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn canvas_workflow_runs_idempotency_and_transitions() {
    let (app, db, ws_id) = setup_app().await;

    let def = json!({
        "version": 1,
        "nodes": [
            { "id": "gen1", "title": "生图步骤", "mediaType": "image", "role": "operation", "operationId": "generate.image", "operationVersion": 1 }
        ],
        "edges": [],
        "outputNodeIds": ["gen1"]
    });
    let (_, created) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows",
        Some(json!({ "name": "运行测试", "description": "", "definition": def })),
    )
    .await;
    let wf_id = created["data"]["id"].as_str().unwrap().to_string();

    // 启动运行并验证 clientOperationId 幂等
    for invalid in [json!({}),json!({"clientOperationId":"  "})] {
        let (st, _) = send_json(&app, Method::POST, &format!("/api/canvas-workflows/{wf_id}/runs"), Some(invalid)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    let (st, run1) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflows/{wf_id}/runs"),
        Some(json!({
            "clientOperationId": "op-123",
            "inputs": {}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run_id = run1["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(run1["data"]["status"], "queued");
    assert_eq!(run1["data"]["steps"].as_array().unwrap().len(), 1);
    assert_eq!(run1["data"]["outputs"], json!([]));

    let (st, run2) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflows/{wf_id}/runs"),
        Some(json!({ "clientOperationId": "op-123", "inputs": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(run2["data"]["id"], run_id);

    // 列表与详情
    let (st, runs) = send_json(
        &app,
        Method::GET,
        &format!("/api/canvas-workflows/{wf_id}/runs"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(runs["data"]["runs"].as_array().unwrap().len(), 1);

    let (st, detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/canvas-workflow-runs/{run_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["data"]["id"], run_id);

    // 非 waiting_selection 时 select-image 返回 400
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/select-image"),
        Some(json!({ "nodeId": "gen1", "resourceId": "res-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 未配置模型时原运行可能已经失败。单独建立可控的运行，避免取消与模型失败竞速。
    let mut stale = repo::create_workflow_run_with_op(
        db.pool(),
        &ws_id,
        None,
        &wf_id,
        1,
        "取消测试".into(),
        def.to_string(),
        json!({"steps":[{"nodeId":"gen1","status":"running"}],"outputs":[]}).to_string(),
        "running".into(),
    )
    .await
    .unwrap();
    let run_id = stale.id.clone();
    let (st, cancelled) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/cancel"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cancelled["data"]["status"], "cancelled");
    assert!(
        !repo::transition_workflow_run(db.pool(), &mut stale, "succeeded", json!({}))
            .await
            .unwrap()
    );

    // 旧运行已有在途生成但没有可核对的任务号。停止动作不能重置这种不确定性。
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/retry"),
        Some(json!({"expectedVersion":cancelled["data"]["version"]})),
    ).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // 从未开始的步骤则没有待核对的扣费，停止后可以明确重试。
    let pending = repo::create_workflow_run_with_op(
        db.pool(), &ws_id, None, &wf_id, 1, "取消未提交步骤".into(), def.to_string(),
        json!({"steps":[{"nodeId":"gen1","status":"pending"}],"outputs":[]}).to_string(),
        "running".into(),
    ).await.unwrap();
    let run_id = pending.id;
    let (st,cancelled) = send_json(
        &app, Method::POST, &format!("/api/canvas-workflow-runs/{run_id}/cancel"), Some(json!({})),
    ).await;
    assert_eq!(st, StatusCode::OK);
    let (st, retried) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/retry"),
        Some(json!({"expectedVersion":cancelled["data"]["version"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(retried["data"]["status"], "queued");
    assert_eq!(retried["data"]["steps"][0]["status"], "pending");

    // 选图与已完成运行的取消由真实生成和选图流程验证。

    // 现有 /api/workflows 兼容路由不受影响
    let (st, legacy_list) = send_json(&app, Method::GET, "/api/workflows", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(legacy_list["data"].is_array());
}

#[tokio::test]
async fn workflow_inputs_require_owned_resources_and_protect_only_references() {
    let (app, db, owner) = setup_app().await;
    let id = "clip-owned";
    let source = repo::create_resource(
        db.pool(),
        &owner,
        repo::CreateResourceInput {
            id: Some(id.into()),
            kind: "video".into(),
            provider: "local".into(),
            object_key: format!("{owner}/{id}.mp4"),
            public_url: String::new(),
            mime_type: "video/mp4".into(),
            size: 100,
            width: 32,
            height: 32,
            duration_ms: 1000,
            etag: String::new(),
        },
    )
    .await
    .unwrap();
    let create = |value: Value| {
        send_json(
            &app,
            Method::POST,
            "/api/canvas-workflows",
            Some(json!({"name":"测试","definition":{"nodes":[value]}})),
        )
    };
    let (status, _) =
        create(json!({"id":"one","mediaType":"video","role":"constant","resourceId":"foreign"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = create(json!({"id":"one","mediaType":"text","role":"constant","text":id})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        repo::find_resource_references(db.pool(), &owner, id)
            .await
            .unwrap()
            .is_empty()
    );
    let (status, _) =
        create(json!({"id":"one","mediaType":"video","role":"constant","resourceId":source.id})).await;
    assert_eq!(status, StatusCode::OK);
    let refs = repo::find_resource_references(db.pool(), &owner, id)
        .await
        .unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].entity_type, "canvas_workflow");
    assert!(
        repo::find_resource_references(db.pool(), "other", id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn team_templates_are_scoped_and_do_not_create_unbilled_runs() {
    use support::request;
    let (app, token) = support::team_app().await;
    let path = "/api/team/canvas-workflows";
    let (_, listed) = request(&app, Method::GET, path, &token, None).await;
    assert_eq!(listed["data"]["workflows"], json!([]), "{listed}");
    let (status, saved) = request(
        &app,
        Method::POST,
        path,
        &token,
        Some(json!({
            "name":"团队剪辑", "definition":{"nodes":[{"id":"video","mediaType":"video","role":"input"}]}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["data"]["id"].as_str().unwrap();
    let (status, editor) =
        request(&app, Method::GET, &format!("{path}/{id}/editor"), &token, None).await;
    assert_eq!(status, StatusCode::OK, "{editor}");
    assert!(
        editor["data"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|op| op["id"] != "image.select")
    );
    assert_eq!(editor["data"]["workflow"]["name"], "团队剪辑");
    let response = app
        .clone()
        .oneshot(
            Request::post(format!("{path}/{id}/runs"))
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (status, history) = request(&app, Method::GET, &format!("{path}/{id}/runs"), &token, None).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["data"]["runs"], json!([]));
    let (status, _) = request(&app, Method::GET, path, "", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

async fn sample_clip(db: &Database, owner: &str, title: &str, with_sound: bool) -> String {
    let file = db.data_dir().join(format!("{title}.mp4"));
    let mut ffmpeg = tokio::process::Command::new(beeftv_media::ffmpeg::resolve_ffmpeg().unwrap());
    ffmpeg.args([
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        if with_sound {
            "color=c=red:s=96x64:r=30:d=1"
        } else {
            "color=c=blue:s=64x96:r=25:d=1"
        },
    ]);
    if with_sound {
        ffmpeg.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:a",
            "aac",
        ]);
    }
    let status = ffmpeg
        .args(["-threads", "1", "-c:v", "libx264"])
        .arg(&file)
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let bytes = tokio::fs::read(&file).await.unwrap();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
    let stored = storage
        .put_bytes(owner, title, None, Some("video/mp4"), &bytes)
        .await
        .unwrap();
    repo::create_resource(
        db.pool(),
        owner,
        repo::CreateResourceInput {
            id: Some(title.into()),
            kind: stored.kind,
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: stored.mime_type,
            size: stored.size,
            width: 0,
            height: 0,
            duration_ms: 0,
            etag: stored.etag,
        },
    )
    .await
    .unwrap()
    .id
}

async fn wait_for_run(app: &Router, run: &Value) -> Value {
    let path = format!(
        "/api/canvas-workflow-runs/{}",
        run["data"]["id"].as_str().unwrap()
    );
    for _ in 0..500 {
        let (_, response) = send_json(app, Method::GET, &path, None).await;
        if !matches!(response["data"]["status"].as_str(), Some("running" | "queued")) {
            return response["data"].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("视频工作流超时");
}

#[tokio::test]
#[ignore = "需要 FFmpeg、FFprobe 和 libx264"]
async fn workflow_video_trim_and_merge_preserve_audio_and_edge_order() {
    let (app, db, owner) = setup_app().await;
    let red = sample_clip(&db, &owner, "red", true).await;
    let blue = sample_clip(&db, &owner, "blue", false).await;
    let def = json!({
        "nodes": [
            {"id":"a","role":"input","mediaType":"video"},
            {"id":"b","role":"constant","mediaType":"video","resourceId":blue},
            {"id":"trim","role":"operation","mediaType":"video","operationId":"video.trim",
             "config":{"startSeconds":0.25,"endSeconds":0.75}},
            {"id":"merge","role":"operation","mediaType":"video","operationId":"video.merge"}
        ],
        "edges":[
            {"fromNodeId":"a","toNodeId":"trim","toPort":"video"},
            {"fromNodeId":"trim","toNodeId":"merge","toPort":"videos","order":1},
            {"fromNodeId":"b","toNodeId":"merge","toPort":"videos","order":0}
        ],
        "outputNodeIds":["merge"]
    });
    let (status, created) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows",
        Some(json!({"name":"视频剪辑与合并","definition":def})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let path = format!(
        "/api/canvas-workflows/{}/runs",
        created["data"]["id"].as_str().unwrap()
    );
    let (status, _) = send_json(
        &app,
        Method::POST,
        &path,
        Some(json!({"clientOperationId":"trim-missing","inputs":{"a":{"resourceId":"missing"}}})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, run) = send_json(
        &app,
        Method::POST,
        &path,
        Some(json!({"clientOperationId":"trim-original","inputs":{"a":{"resourceId":red}}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    let result = wait_for_run(&app, &run).await;
    assert_eq!(result["status"], "succeeded", "{result}");
    let output_id = result["outputs"][0]["resourceId"].as_str().unwrap();
    let row = repo::get_resource(db.pool(), &owner, output_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.width, row.height), (64, 96));
    assert!(row.duration_ms.abs_diff(1500) <= 100, "{}", row.duration_ms);
    let path = LocalResourceStore::from_data_dir(db.data_dir())
        .resolve_path(&row.object_key)
        .unwrap();
    let facts = beeftv_media::probe::probe_local(path).await.unwrap();
    assert!(facts.has_audio && facts.has_video);
    let refs = repo::find_resource_references(db.pool(), &owner, output_id)
        .await
        .unwrap();
    assert!(refs.iter().any(|item| item.entity_type == "canvas_workflow_run"));
    assert!(
        !std::fs::read_dir(db.data_dir())
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".workflow-"))
    );
}
