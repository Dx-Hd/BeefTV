use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::Response,
    Router,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    build_router,
    security::{RateLimiter, SecurityConfig},
    AppState,
};
use beeftv_db::{repo, Database, DbConfig};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{json, Value};
use tower::ServiceExt as _;
use uuid::Uuid;

async fn setup_app() -> (Router, Database, String) {
    let dir = std::env::temp_dir().join(format!("beeftv-wf-api-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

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
    let ops = WorkspaceOps::new(db.clone(), ws.id.clone(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);

    let app = build_router(AppState {
        db: db.clone(),
        workspace_id: ws.id.clone(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    });
    (app, db, ws.id)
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
    let resp: Response = app.clone().oneshot(builder.body(req_body).unwrap()).await.unwrap();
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

    // 1. operations 列表包含全部 7 个核心操作
    let (st, ops_body) = send_json(&app, Method::GET, "/api/canvas-workflow-operations", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ops_body["code"], 0);
    let ops = ops_body["data"]["operations"].as_array().unwrap();
    let op_ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
    for expected in [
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
    assert_eq!(created["data"]["definition"]["nodes"].as_array().unwrap().len(), 2);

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
    assert_eq!(editor["data"]["operations"].as_array().unwrap().len(), 7);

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
    let (st, del) = send_json(&app, Method::DELETE, &format!("/api/canvas-workflows/{wf_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["data"]["id"], wf_id);

    let (st, _) = send_json(&app, Method::GET, &format!("/api/canvas-workflows/{wf_id}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = send_json(&app, Method::DELETE, &format!("/api/canvas-workflows/{wf_id}"), None).await;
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
    let (st, run1) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflows/{wf_id}/runs"),
        Some(json!({
            "clientOperationId": "op-123",
            "inputs": { "n1": { "text": "hello" } }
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

    let (st, detail) = send_json(&app, Method::GET, &format!("/api/canvas-workflow-runs/{run_id}"), None).await;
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

    // cancel -> cancelled -> retry -> queued
    let (st, cancelled) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/cancel"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cancelled["data"]["status"], "cancelled");

    let (st, retried) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/retry"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(retried["data"]["status"], "queued");
    assert_eq!(retried["data"]["steps"][0]["status"], "pending");

    // 模拟 waiting_selection 后执行 select-image 成功
    let waiting_state = json!({
        "steps": [{
            "nodeId": "gen1",
            "title": "生图步骤",
            "status": "waiting_selection",
            "candidates": [{ "resourceId": "res-1" }, { "resourceId": "res-2" }]
        }],
        "outputs": []
    });
    repo::update_workflow_run_state(db.pool(), &ws_id, &run_id, "running", &waiting_state.to_string())
        .await
        .unwrap();

    let (st, selected) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/select-image"),
        Some(json!({ "nodeId": "gen1", "resourceId": "res-2" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(selected["data"]["status"], "succeeded");
    assert_eq!(selected["data"]["steps"][0]["resourceId"], "res-2");
    assert_eq!(selected["data"]["outputs"][0]["resourceId"], "res-2");

    // 已结束运行无法 cancel
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflow-runs/{run_id}/cancel"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 现有 /api/workflows 兼容路由不受影响
    let (st, legacy_list) = send_json(&app, Method::GET, "/api/workflows", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(legacy_list["data"].is_array());
}
