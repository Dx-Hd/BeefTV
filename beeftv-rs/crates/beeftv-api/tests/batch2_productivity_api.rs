use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::Response,
    Router,
};
use beeftv_agent::{build_rich_system_prompt, extract_and_apply_canvas_ops, AgentRuntime};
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
use std::time::Duration;
use tower::ServiceExt as _;
use uuid::Uuid;

async fn setup_env() -> (Router, WorkspaceOps) {
    let dir = std::env::temp_dir().join(format!("beeftv-batch2-api-{}", Uuid::new_v4()));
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
    let agent = AgentRuntime::new(ops.clone());

    let router = build_router(AppState {
        db,
        workspace_id: ws.id,
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    });
    (router, ops)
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
async fn batch2_asset_upsert_folder_move_and_get_envelope() {
    let (app, ops) = setup_env().await;
    let media = repo::create_resource(
        ops.db().pool(),
        ops.workspace_id(),
        repo::CreateResourceInput {
            id: None,
            kind: "image".into(),
            provider: "local".into(),
            object_key: "fixture/hero.png".into(),
            public_url: String::new(),
            mime_type: "image/png".into(),
            size: 200,
            width: 12,
            height: 18,
            duration_ms: 0,
            etag: "fixture".into(),
        },
    )
    .await
    .unwrap();
    let (status, folder) = send_json(
        &app,
        Method::POST,
        "/api/asset-folders",
        Some(json!({"name":"角色"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{folder}");
    let folder_id = folder["data"]["folder"]["id"].as_str().unwrap();

    let (st, put_res) = send_json(
        &app,
        Method::PUT,
        "/api/assets/char-hero-1",
        Some(json!({
            "asset": {
                "id": "char-hero-1",
                "kind": "image",
                "category": "character",
                "status": "confirmed",
                "title": "林晚",
                "tags": [], "coverUrl": "",
                "data": { "storageKey": format!("resource:{}",media.id), "mimeType":"image/png","width":12,"height":18,"bytes":200 }
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(put_res["data"]["asset"]["id"], "char-hero-1");
    assert_eq!(put_res["data"]["asset"]["title"], "林晚");

    let (st, get_res) = send_json(&app, Method::GET, "/api/assets/char-hero-1", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_res["data"]["asset"]["category"], "character");

    let (st, move_res) = send_json(
        &app,
        Method::PATCH,
        "/api/assets/folder",
        Some(json!({ "assetIds": ["char-hero-1"], "folderId": folder_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(move_res["data"]["folderId"], folder_id);
    assert_eq!(move_res["data"]["assetIds"], json!(["char-hero-1"]));

    let (st, list_res) = send_json(&app, Method::GET, "/api/assets?page=1&pageSize=20", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_res["data"]["assets"][0]["folderId"], folder_id);
    assert_eq!(list_res["data"]["categoryCounts"]["character"], 1);
}

#[tokio::test]
async fn batch2_agent_reads_real_node_schema_and_applies_canvas_ops() {
    let (app, ops) = setup_env().await;

    let doc = json!({
        "nodes": [
            {
                "id": "node-script-1",
                "type": "text",
                "title": "第一场雨夜",
                "position": { "x": 100, "y": 100 },
                "width": 320,
                "height": 220,
                "metadata": {
                    "prompt": "悬疑冷色雨夜",
                    "content": "女主推开便利店门，霓虹倒影晃动。",
                    "model": "demo-text",
                    "size": "9:16"
                }
            }
        ],
        "connections": []
    });
    let (st, created) = send_json(
        &app,
        Method::POST,
        "/api/canvas-projects",
        Some(json!({ "title": "第1集", "project": doc })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let canvas_id = created["data"]["project"]["id"].as_str().unwrap().to_string();

    let summary = ops.get_canvas_summary(&canvas_id).await.unwrap();
    assert_eq!(summary.nodes[0].label, "第一场雨夜");
    assert_eq!(summary.nodes[0].prompt, "悬疑冷色雨夜");
    assert!(summary.nodes[0].content_excerpt.contains("便利店门"));

    let prompt = build_rich_system_prompt(
        &ops,
        Some(&summary),
        Some(&doc),
        &["node-script-1".to_string()],
        &[],
        Some("canvas"),
    )
    .await;
    assert!(prompt.contains("第一场雨夜"));
    assert!(prompt.contains("霓虹倒影晃动"));
    assert!(prompt.contains("beeftv-canvas-ops"));

    let reply = "已拆解两个镜头：\n```beeftv-canvas-ops\n{\"createNodes\":[{\"type\":\"image\",\"title\":\"镜头1首帧\",\"prompt\":\"雨夜门厅\",\"size\":\"9:16\"},{\"type\":\"video\",\"title\":\"镜头1视频\",\"prompt\":\"缓慢推进\",\"size\":\"9:16\"}],\"connectSequentially\":true}\n```";
    let (ro_reply, ro_change) =
        extract_and_apply_canvas_ops(&ops, &canvas_id, Some("read-only"), reply.to_string()).await;
    assert_eq!(ro_reply, reply);
    assert!(ro_change.is_none());

    let (clean_reply, change) =
        extract_and_apply_canvas_ops(&ops, &canvas_id, Some("canvas"), reply.to_string()).await;
    assert_eq!(clean_reply, "已拆解两个镜头：");
    let ch = change.expect("should return canvas change");
    assert_eq!(ch["createdNodeIds"].as_array().unwrap().len(), 2);
    assert_eq!(ch["createdEdgeIds"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn batch2_workflow_executor_advances_run_out_of_queued() {
    let (app, _ops) = setup_env().await;

    let def = json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "title": "分镜拆解", "mediaType": "text", "role": "operation", "operationId": "generate.text", "operationVersion": 1 }
        ],
        "edges": [],
        "outputNodeIds": ["t1"]
    });
    let (st, created) = send_json(
        &app,
        Method::POST,
        "/api/canvas-workflows",
        Some(json!({ "name": "DAG执行测试", "description": "", "definition": def })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wf_id = created["data"]["id"].as_str().unwrap().to_string();

    let (st, started) = send_json(
        &app,
        Method::POST,
        &format!("/api/canvas-workflows/{wf_id}/runs"),
        Some(json!({ "clientOperationId": "dag-run", "inputs": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run_id = started["data"]["id"].as_str().unwrap().to_string();

    // Poll briefly until background executor advances out of queued -> failed (no text model configured)
    let mut final_status = String::new();
    for _ in 0..30 {
        let (_, detail) = send_json(
            &app,
            Method::GET,
            &format!("/api/canvas-workflow-runs/{run_id}"),
            None,
        )
        .await;
        let status = detail["data"]["status"].as_str().unwrap_or("").to_string();
        if status != "queued" && status != "running" {
            final_status = status;
            assert!(detail["data"]["error"].as_str().is_some_and(|e| e.contains("文本模型")));
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_status, "failed", "executor must leave queued state");
}
