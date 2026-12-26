#[path = "support/assistant.rs"]
mod assistant;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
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
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt as _;
use uuid::Uuid;

struct TestHarness {
    app: axum::Router,
    db: Database,
    workspace_id: String,
    dir: PathBuf,
    worker: beeftv_tasks::worker::TaskWorkerHandle,
}

impl TestHarness {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-assistant-compat-{}", Uuid::new_v4()));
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
            worker: worker.clone(),
            agent,
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });

        let app = assistant::authenticated(app, &dir, None).await;
        Self {
            app,
            db,
            workspace_id: ws.id,
            dir,
            worker,
        }
    }

    async fn canvas(&self) -> String {
        repo::create_canvas_project(
            self.db.pool(),
            &self.workspace_id,
            None,
            "助手测试".to_owned(),
            json!({"nodes":[],"connections":[]}).to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap()
        .id
    }

    fn cleanup(self) {
        self.worker.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn read_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn read_ndjson_lines(resp: Response) -> Vec<Value> {
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid ndjson line"))
        .collect()
}

#[tokio::test]
async fn ui_session_status_sessions_lifecycle_and_aux_endpoints() {
    let h = TestHarness::new().await;

    // 1. POST /api/assistant/ui-session
    let ui_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/ui-session")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_json = read_json(ui_resp).await;
    assert_eq!(ui_json["code"], 0);
    let token = ui_json["data"]["token"].as_str().unwrap();
    assert!(token.len() >= 32);
    let expires_at = DateTime::parse_from_rfc3339(ui_json["data"]["expiresAt"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let ttl = (expires_at - Utc::now()).num_seconds();
    assert!((1780..=1800).contains(&ttl));

    // 2. GET /api/assistant/status (未配置 model-config.json)
    let st_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/assistant/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(st_resp.status(), StatusCode::OK);
    let st_json = read_json(st_resp).await;
    assert_eq!(st_json["data"]["available"], false);
    assert_eq!(st_json["data"]["reason"], "model_not_configured");
    assert_eq!(st_json["data"]["runtime"], "rust-durable");
    assert!(st_json["data"].as_object().unwrap().contains_key("hostUrl"));
    assert!(st_json["data"].get("model").is_none());

    // 3. POST /api/assistant/host/restart
    let restart_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/host/restart")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(restart_resp.status(), StatusCode::OK);
    assert_eq!(read_json(restart_resp).await["data"]["restarted"], true);

    // 4. 空画布读取 history 绝不 404，返回空结构
    let canvas = h.canvas().await;
    let canvas_id = canvas.as_str();
    let empty_hist_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/assistant/history?canvasId={canvas_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_hist_resp.status(), StatusCode::OK);
    let empty_hist = read_json(empty_hist_resp).await;
    assert_eq!(empty_hist["code"], 0);
    assert_eq!(empty_hist["data"]["sessionId"], "");
    assert!(empty_hist["data"]["plan"].is_null());
    assert_eq!(empty_hist["data"]["turns"], json!([]));
    assert!(empty_hist["data"]["active"].is_null());

    // 5. GET /api/assistant/sessions?canvasId=... 初始为空列表
    let empty_list = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assistant/sessions?canvasId={canvas_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(empty_list["data"]["currentSessionId"].is_null());
    assert_eq!(empty_list["data"]["sessions"], json!([]));

    // 6. POST /api/assistant/sessions 兼容 canvasId，同时返回 id 与 sessionId
    let s1 = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/sessions")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "canvasId": canvas_id }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let s1_id = s1["data"]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(s1["data"]["id"].as_str().unwrap(), s1_id);
    assert_eq!(s1["data"]["canvasProjectId"].as_str().unwrap(), canvas_id);

    let s2 = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/sessions")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "canvasProjectId": canvas_id, "title": "第二条对话" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let s2_id = s2["data"]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(s2["data"]["id"].as_str().unwrap(), s2_id);

    // 不带 canvasId 的 GET /api/assistant/sessions 保持数组向后兼容
    let legacy_list = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/assistant/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(legacy_list["data"].is_array());
    assert_eq!(legacy_list["data"].as_array().unwrap().len(), 2);

    // 带 canvasId 时 currentSessionId 应指向最新创建的 s2
    let list_with_canvas = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assistant/sessions?canvasId={canvas_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(list_with_canvas["data"]["currentSessionId"], s2_id);
    assert_eq!(
        list_with_canvas["data"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // 7. POST /api/assistant/sessions/activate 切换回 s1
    let act = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/sessions/activate")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "canvasId": canvas_id, "sessionId": s1_id }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(act["data"]["sessionId"], s1_id);

    let after_act = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assistant/sessions?canvasId={canvas_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(after_act["data"]["currentSessionId"], s1_id);

    // 8. DELETE /api/assistant/sessions/{id} 删除当前会话 s1，回退 currentSessionId 到 s2
    let del1 = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!(
                        "/api/assistant/sessions/{s1_id}?canvasId={canvas_id}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(del1["data"]["deleted"], true);
    assert_eq!(del1["data"]["sessionId"], s1_id);
    assert_eq!(del1["data"]["currentSessionId"], s2_id);

    // 删除最后一条会话 s2，currentSessionId 应为 null
    let del2 = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!(
                        "/api/assistant/sessions/{s2_id}?canvasId={canvas_id}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(del2["data"]["deleted"], true);
    assert!(del2["data"]["currentSessionId"].is_null());

    // 9. cancel / steer / continuations / generation-orders
    let cancel_idle = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/cancel")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "canvasId": canvas_id }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cancel_idle["data"]["state"], "finished");

    let steer = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/steer")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "canvasId": canvas_id, "message": "补充说明" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(steer["code"], 400);
    assert!(steer["data"].is_null());

    let cont = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assistant/continuations?canvasId={canvas_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cont["data"], json!([]));

    let cont_cancel = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/continuations/cancel")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"canvasId":canvas_id}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cont_cancel["code"], 400);
    assert!(cont_cancel["data"].is_null());

    let orders = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/assistant/generation-orders?canvasId={canvas_id}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(orders["data"]["orders"], json!([]));

    h.cleanup();
}

#[tokio::test]
async fn chat_ndjson_handles_unconfigured_streaming_history_and_errors() {
    let h = TestHarness::new().await;

    let canvas = repo::create_canvas_project(
        h.db.pool(),
        &h.workspace_id,
        None,
        "雨夜悬疑第一集".to_string(),
        json!({
            "nodes": [
                { "id": "n-1", "type": "storyboard", "data": { "label": "开场雨夜天台" } }
            ]
        })
        .to_string(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();

    // Case A: 未配置 model-config.json 时，chat 仍自动创建会话并返回带 model_not_configured 的 turn_end
    let uncfg_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "canvasId": canvas.id,
                        "message": "帮我扩写第一场分镜"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(uncfg_resp.status(), StatusCode::OK);
    let ct = uncfg_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(ct.starts_with("application/x-ndjson"));
    let lines = read_ndjson_lines(uncfg_resp).await;
    assert!(lines.len() >= 2);
    assert_eq!(lines[0]["type"], "session");
    let auto_session_id = lines[0]["sessionId"].as_str().unwrap().to_string();
    assert!(!auto_session_id.is_empty());
    let turn_end = lines.last().unwrap();
    assert_eq!(turn_end["type"], "turn_end");
    assert_eq!(turn_end["errorReason"], "model_not_configured");
    assert!(turn_end["error"].as_str().is_some());

    // 启动本地模拟 OpenAI-compatible SSE 上游服务
    let captured_body = Arc::new(tokio::sync::Mutex::new(String::new()));
    let captured_auth = Arc::new(tokio::sync::Mutex::new(String::new()));
    let captured_body_bg = Arc::clone(&captured_body);
    let captured_auth_bg = Arc::clone(&captured_auth);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let body_slot = Arc::clone(&captured_body_bg);
            let auth_slot = Arc::clone(&captured_auth_bg);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let hdr_end = loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..hdr_end]).to_string();
                let auth_hdr = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("authorization")
                            .then(|| v.trim().to_string())
                    })
                    .unwrap_or_default();
                let cl: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < hdr_end + cl {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let req_body =
                    String::from_utf8_lossy(&buf[hdr_end..hdr_end + cl.min(buf.len() - hdr_end)])
                        .to_string();
                *body_slot.lock().await = req_body.clone();
                *auth_slot.lock().await = auth_hdr.clone();

                if auth_hdr.contains("bad-token") {
                    let err_body = r#"{"error":{"message":"invalid credentials bad-token"}}"#;
                    let raw = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        err_body.len(),
                        err_body
                    );
                    let _ = sock.write_all(raw.as_bytes()).await;
                    return;
                }

                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"第一镜：\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"冷雨落在天台边缘。\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                let raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(raw.as_bytes()).await;
            });
        }
    });

    // 写入 data_dir/model-config.json
    let test_key = "test-channel-cred-never-leak";
    let model_cfg = json!({
        "revision": 2,
        "config": {
            "textModel": "ch-local::story-writer-v1",
            "channels": [
                {
                    "id": "ch-local",
                    "name": "测试文本渠道",
                    "baseUrl": format!("http://{addr}/v1"),
                    "apiKey": test_key,
                    "models": ["story-writer-v1"],
                    "enabled": true
                }
            ]
        }
    });
    std::fs::write(
        h.dir.join("model-config.json"),
        serde_json::to_string_pretty(&model_cfg).unwrap(),
    )
    .unwrap();

    // 验证 GET /api/assistant/status 带上已配置模型且不泄露密钥
    let status_with_model = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/assistant/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status_with_model["data"]["available"], true);
    assert_eq!(status_with_model["data"]["model"]["id"], "story-writer-v1");
    assert_eq!(status_with_model["data"]["model"]["channelId"], "ch-local");
    assert_eq!(
        status_with_model["data"]["model"]["channelName"],
        "测试文本渠道"
    );
    assert!(!status_with_model.to_string().contains(test_key));

    // Case B: 真实 NDJSON 流式对话 + 持久化 + history 聚合校验
    let chat_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "canvasId": canvas.id,
                        "sessionId": auto_session_id,
                        "selectedNodeIds": ["n-1"],
                        "message": "给开场天台补一段镜头描写"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), StatusCode::OK);
    let stream_lines = read_ndjson_lines(chat_resp).await;
    assert_eq!(stream_lines[0]["type"], "session");
    assert_eq!(stream_lines[0]["sessionId"], auto_session_id);

    let deltas: String = stream_lines
        .iter()
        .filter(|l| l["type"] == "text_delta")
        .filter_map(|l| l["delta"].as_str())
        .collect();
    assert_eq!(deltas, "第一镜：冷雨落在天台边缘。");

    let snapshot = stream_lines
        .iter()
        .find(|l| l["type"] == "text_snapshot")
        .expect("should emit text_snapshot");
    assert_eq!(snapshot["text"], "第一镜：冷雨落在天台边缘。");

    let end = stream_lines.last().unwrap();
    assert_eq!(end["type"], "turn_end");
    assert_eq!(end["sessionId"], auto_session_id);
    assert_eq!(end["reply"], "第一镜：冷雨落在天台边缘。");
    assert!(end["error"].is_null());
    assert_eq!(end["cancelled"], false);
    let turn_id = end["turnId"].as_str().unwrap().to_string();
    assert!(!turn_id.is_empty());

    // 确认上游收到画布摘要（标题与节点）
    let sent_body = captured_body.lock().await.clone();
    assert!(sent_body.contains("雨夜悬疑第一集"));
    assert!(sent_body.contains("开场雨夜天台"));
    assert!(sent_body.contains("story-writer-v1"));

    // 确认 history 聚合为 AssistantTurn[] 且 turnId 与 turn_end 完全对齐
    let hist = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assistant/history?canvasId={}", canvas.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(hist["data"]["sessionId"], auto_session_id);
    let turns = hist["data"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["errorReason"], "model_not_configured");
    let turns = &turns[1..];
    assert_eq!(turns[0]["turnId"], turn_id);
    assert_eq!(turns[0]["userText"], "给开场天台补一段镜头描写");
    assert_eq!(turns[0]["reply"], "第一镜：冷雨落在天台边缘。");
    assert_eq!(turns[0]["cancelled"], false);
    assert!(turns[0]["error"].is_null());

    // 确认 sessions 列表 turnCount = 1
    let sess_list = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assistant/sessions?canvasId={}", canvas.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sess_list["data"]["currentSessionId"], auto_session_id);
    // 不可用模型的轮次也有持久回执，列表和详情必须一致。
    assert_eq!(sess_list["data"]["sessions"][0]["turnCount"], 2);

    // Case C: 上游 401 报错安全脱敏，绝不泄露密钥
    let bad_cfg = json!({
        "revision": 3,
        "config": {
            "textModel": "ch-local::story-writer-v1",
            "channels": [
                {
                    "id": "ch-local",
                    "name": "测试文本渠道",
                    "baseUrl": format!("http://{addr}/v1"),
                    "apiKey": "bad-token-secret-xyz",
                    "models": ["story-writer-v1"],
                    "enabled": true
                }
            ]
        }
    });
    std::fs::write(
        h.dir.join("model-config.json"),
        serde_json::to_string_pretty(&bad_cfg).unwrap(),
    )
    .unwrap();

    let err_resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "canvasId": canvas.id,
                        "sessionId": auto_session_id,
                        "message": "再写一镜"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let err_lines = read_ndjson_lines(err_resp).await;
    let err_end = err_lines.last().unwrap();
    assert_eq!(err_end["type"], "turn_end");
    assert_eq!(err_end["errorReason"], "provider_error");
    assert!(err_end["error"].as_str().unwrap().contains("401"));
    assert!(!err_end.to_string().contains("bad-token-secret-xyz"));

    upstream.abort();
    h.cleanup();
}

#[tokio::test]
async fn cancel_active_chat_stops_inflight_stream() {
    let h = TestHarness::new().await;

    let started = Arc::new(Notify::new());
    let started_bg = Arc::clone(&started);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let slow_upstream = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut tmp = [0u8; 2048];
            let _ = sock.read(&mut tmp).await;
            started_bg.notify_one();
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        }
    });

    let cfg = json!({
        "revision": 1,
        "config": {
            "textModel": "ch-slow::slow-model",
            "channels": [
                {
                    "id": "ch-slow",
                    "name": "慢响应测试渠道",
                    "baseUrl": format!("http://{addr}/v1"),
                    "apiKey": "",
                    "models": ["slow-model"],
                    "enabled": true
                }
            ]
        }
    });
    std::fs::write(
        h.dir.join("model-config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    let request_canvas = h.canvas().await;
    let cancel_canvas = request_canvas.clone();
    let app_chat = h.app.clone();
    let chat_task = tokio::spawn(async move {
        let resp = app_chat
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/chat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "canvasId": request_canvas,
                            "requestId": "req-cancel-1",
                            "message": "长耗时任务"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        read_ndjson_lines(resp).await
    });

    tokio::time::timeout(std::time::Duration::from_secs(15), started.notified())
        .await
        .expect("model request not received");

    let cancel_resp = read_json(
        h.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assistant/cancel")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "canvasId": cancel_canvas,
                            "requestId": "req-cancel-1"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cancel_resp["data"]["state"], "stopped");

    let lines = chat_task.await.unwrap();
    let end = lines.last().unwrap();
    assert_eq!(end["type"], "turn_end");
    assert_eq!(end["cancelled"], true);

    slow_upstream.abort();
    h.cleanup();
}
