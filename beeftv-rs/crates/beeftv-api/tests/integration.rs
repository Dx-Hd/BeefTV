use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    response::Response,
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

#[path="support/assistant.rs"]
mod assistant;

async fn read_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn full_api_security_contracts_and_workflows() {
    let dir = std::env::temp_dir().join(format!("beeftv-api-it-{}", Uuid::new_v4()));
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
        2,
    );
    let ops = WorkspaceOps::new(db.clone(), ws.id.clone(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);

    let app = build_router(AppState {
        db: db.clone(),
        workspace_id: ws.id.clone(),
        text_replay,
        storage: storage.clone(),
        plugin_registry,
        worker: worker.clone(),
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    });

    // 1. 未知 /api/ops/{op} 必须返回 501，杜绝假成功
    let unknown_op = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/unknown.fake.op")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "params": {} }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_op.status(), StatusCode::NOT_IMPLEMENTED);

    // 2. 旧 /api/agent/* 不再注册，统一走 /api/assistant/*
    let legacy_agent = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/agent/sessions")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(legacy_agent.status(), StatusCode::NOT_FOUND);

    // 3. 供应商密钥写入 model_channels 且脱敏返回
    let prov_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/settings/providers")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "provider": "openai",
                        "baseUrl": "https://api.example.invalid/v1",
                        "apiKey": "sk-secret-do-not-leak",
                        "secretKey": "sk-jwt-secret",
                        "defaultModel": "gpt-4o-mini"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prov_resp.status(), StatusCode::OK);
    let prov_json = read_json(prov_resp).await;
    assert_eq!(prov_json["data"]["hasApiKey"], true);
    assert_eq!(prov_json["data"]["hasSecretKey"], true);
    assert!(!prov_json.to_string().contains("sk-secret-do-not-leak"));
    assert!(!prov_json.to_string().contains("sk-jwt-secret"));

    let app=assistant::authenticated(app,&dir,None).await;
    // 4. /api/assistant/* 会话与提案审批闭环
    let canvas = repo::create_canvas_project(
        db.pool(),
        &ws.id,
        None,
        "全链路集成画布".into(),
        r#"{"nodes":[]}"#.into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();

    let sess_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/sessions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "title": "端到端会话",
                        "canvasProjectId": canvas.id,
                        "provider": "mock",
                        "maxBudgetCents": 100
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sess_resp.status(), StatusCode::OK);
    let session_id = read_json(sess_resp).await["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let msg_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/assistant/sessions/{session_id}/messages"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "content": "帮我新增一个开场分镜节点" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let proposal_id = read_json(msg_resp).await["data"]["proposal"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let approve_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/assistant/proposals/{proposal_id}/approve"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    assert_eq!(read_json(approve_resp).await["data"]["status"], "applied");

    // 5. 资源引用保护（409）与 Range 206 下载
    let stored = storage
        .put_bytes(&ws.id, "res-range-1", Some("clip.bin"), Some("application/octet-stream"), b"0123456789ABCDEF")
        .await
        .unwrap();
    let res_row = repo::create_resource(
        db.pool(),
        &ws.id,
        repo::CreateResourceInput {
            id: Some("res-range-1".into()),
            kind: "file".into(),
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: "application/octet-stream".into(),
            size: 16,
            width: 0,
            height: 0,
            duration_ms: 0,
            etag: stored.etag,
        },
    )
    .await
    .unwrap();

    let range_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{}/content", res_row.id))
                .header(header::RANGE, "bytes=2-5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 2-5/16"
    );
    let range_bytes = axum::body::to_bytes(range_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&range_bytes[..], b"2345");

    // 普通文件不能作为封面，已被项目引用的图片也不能直接删除。
    let invalid = repo::create_project(
        db.pool(),
        &ws.id,
        repo::CreateProjectInput {
            name: "无效封面".into(),
            cover_resource_id: res_row.id.clone(),
            ..Default::default()
        },
    ).await;
    assert!(matches!(invalid, Err(beeftv_db::DbError::Invalid(_))));
    let pixel = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";
    let stored = storage
        .put_bytes(&ws.id, "res-cover", Some("cover.gif"), Some("image/gif"), pixel)
        .await
        .unwrap();
    let cover = repo::create_resource(
        db.pool(),
        &ws.id,
        repo::CreateResourceInput {
            id: Some("res-cover".into()),
            kind: "image".into(),
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: "image/gif".into(),
            size: pixel.len() as i64,
            width: 1,
            height: 1,
            duration_ms: 0,
            etag: stored.etag,
        },
    ).await.unwrap();
    let _proj = repo::create_project(
        db.pool(),
        &ws.id,
        repo::CreateProjectInput {
            name: "引用保护项目".into(),
            project_type: "short_drama".into(),
            aspect_ratio: "16:9".into(),
            source_type: "original".into(),
            description: String::new(),
            folder_id: String::new(),
            cover_resource_id: cover.id.clone(),
            style_preset_id: String::new(),
            style_profile_json: "{}".into(),
        },
    )
    .await
    .unwrap();
    let del_blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/resources/{}", cover.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_blocked.status(), StatusCode::CONFLICT);

    // 6. 团队认证（PBKDF2）、权限校验（普通成员刷积分/提权 owner 必须返回 403）
    let reg1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/register")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "login": "owner1", "displayName": "所有者", "password": "password123" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reg1.status(), StatusCode::OK);
    let token1 = read_json(reg1).await["data"]["session"]
        .as_str()
        .unwrap()
        .to_string();

    let team_create = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/teams")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token1}"))
                .body(Body::from(
                    json!({ "name": "越界剧组", "initialCredits": 200 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(team_create.status(), StatusCode::OK);
    let team_json = read_json(team_create).await;
    let team_id = team_json["data"]["team"]["id"].as_str().unwrap().to_string();
    let invite_code = team_json["data"]["team"]["inviteCode"]
        .as_str()
        .unwrap()
        .to_string();

    let reg2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/register")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "login": "member1", "displayName": "成员", "password": "password456" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let token2 = read_json(reg2).await["data"]["session"]
        .as_str()
        .unwrap()
        .to_string();

    let join_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/join")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token2}"))
                .body(Body::from(json!({ "inviteCode": invite_code }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(join_resp.status(), StatusCode::OK);

    // 普通成员试图刷积分 -> 403
    let member_credits = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/team/teams/{team_id}/credits"))
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token2}"))
                .body(Body::from(json!({ "delta": 9999, "reason": "hack" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_credits.status(), StatusCode::FORBIDDEN);

    // 普通成员试图添加成员 -> 403
    let member_add = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/team/teams/{team_id}/members"))
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token2}"))
                .body(Body::from(json!({ "displayName": "intruder", "role": "owner" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_add.status(), StatusCode::FORBIDDEN);

    // 所有者试图授予 owner 角色 -> 403
    let grant_owner = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/team/teams/{team_id}/members"))
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token1}"))
                .body(Body::from(json!({ "displayName": "other", "role": "owner" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(grant_owner.status(), StatusCode::FORBIDDEN);

    // 所有者合法扣减积分 -> 200
    let owner_credits = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/team/teams/{team_id}/credits"))
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token1}"))
                .body(Body::from(json!({ "delta": -50, "reason": "渲染消耗", "operationId": "render-one", "expectedBalance": 200 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner_credits.status(), StatusCode::OK);
    assert_eq!(read_json(owner_credits).await["data"]["balanceAfter"], 150);

    // 连续 5 次错误密码后账号被锁定 -> 429
    for _ in 0..5 {
        let bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/team/account/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "login": "member1", "password": "wrong-password" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }
    let locked = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/account/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "login": "member1", "password": "password456" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);

    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ai_relay_chunked_upload_and_compat_ops() {
    use axum::{
        body::Bytes,
        http::HeaderMap,
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };

    // Local mock upstream server
    let mock_router = Router::new()
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert_eq!(auth, "Bearer sk-relay-secret-999");
                Json(json!({ "echo": "leak sk-relay-secret-999 here" }))
            }),
        )
        .route(
            "/v1beta/models/gemini:generateContent",
            post(|headers: HeaderMap| async move {
                let key = headers
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert_eq!(key, "sk-gemini-test");
                Json(json!({ "ok": true, "provider": "gemini" }))
            }),
        )
        .route(
            "/v1/messages",
            post(|headers: HeaderMap| async move {
                assert_eq!(
                    headers.get("x-api-key").and_then(|v| v.to_str().ok()),
                    Some("sk-claude-test")
                );
                assert_eq!(
                    headers
                        .get("anthropic-version")
                        .and_then(|v| v.to_str().ok()),
                    Some("2023-06-01")
                );
                Json(json!({ "ok": true, "provider": "claude" }))
            }),
        )
        .route(
            "/v1/sse",
            post(|| async move {
                let chunks = vec![
                    Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: leak sk-sse-")),
                    Ok::<Bytes, std::io::Error>(Bytes::from_static(b"split-secret done\n\n")),
                ];
                let stream = futures::stream::iter(chunks);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    Body::from_stream(stream),
                )
                    .into_response()
            }),
        )
        .route(
            "/v1/models",
            get(|| async move { Json(json!({ "data": [{ "id": "gpt-4o" }] })) }),
        )
        .route(
            "/v1beta/models",
            get(|| async move {
                Json(json!({ "models": [{ "name": "models/gemini-2.5-flash" }] }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let dir = std::env::temp_dir().join(format!("beeftv-api-p3-{}", Uuid::new_v4()));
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
        2,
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

    // 1. /api/ai/custom JSON relay (openai + redaction + security headers)
    let openai_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/custom")
                .header(header::AUTHORIZATION, "Bearer sk-relay-secret-999")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    "x-canvas-upstream-url",
                    format!("{mock_base}/v1/chat/completions"),
                )
                .header("x-canvas-upstream-format", "openai")
                .body(Body::from(json!({ "model": "gpt-4o" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(openai_resp.status(), StatusCode::OK);
    assert_eq!(
        openai_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        openai_resp
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let openai_json = read_json(openai_resp).await;
    assert_eq!(openai_json["echo"], "leak [REDACTED] here");

    // gemini & claude auth rebuilding
    let gemini_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/custom")
                .header(header::AUTHORIZATION, "Bearer sk-gemini-test")
                .header(
                    "x-canvas-upstream-url",
                    format!("{mock_base}/v1beta/models/gemini:generateContent"),
                )
                .header("x-canvas-upstream-format", "gemini")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gemini_resp.status(), StatusCode::OK);

    let claude_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/custom")
                .header(header::AUTHORIZATION, "Bearer sk-claude-test")
                .header(
                    "x-canvas-upstream-url",
                    format!("{mock_base}/v1/messages"),
                )
                .header("x-canvas-upstream-format", "claude")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(claude_resp.status(), StatusCode::OK);

    // 2. /api/ai/custom SSE relay with split-chunk secret redaction
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/custom")
                .header(header::AUTHORIZATION, "Bearer sk-sse-split-secret")
                .header(header::ACCEPT, "text/event-stream")
                .header("x-canvas-upstream-url", format!("{mock_base}/v1/sse"))
                .header("x-canvas-upstream-format", "openai")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_resp
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    let sse_body = axum::body::to_bytes(sse_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let sse_text = String::from_utf8(sse_body.to_vec()).unwrap();
    assert!(
        sse_text.contains("[REDACTED]") && !sse_text.contains("sk-sse-split-secret"),
        "expected split SSE secret redaction, got: {sse_text}"
    );

    // 3. /api/ai/custom SSRF block on link-local metadata IP
    let ssrf_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/ai/custom")
                .header(header::AUTHORIZATION, "Bearer sk-any")
                .header(
                    "x-canvas-upstream-url",
                    "http://169.254.169.254/latest/meta-data",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ssrf_resp.status(), StatusCode::FORBIDDEN);

    // 4. /api/ai/models (openai & gemini) + /api/ai/request-urls
    let models_openai = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "baseUrl": mock_base,
                        "apiKey": "sk-m",
                        "apiFormat": "openai"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models_openai.status(), StatusCode::OK);
    assert_eq!(read_json(models_openai).await["data"]["models"][0]["id"], "gpt-4o");

    let models_gemini = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "baseUrl": mock_base,
                        "apiKey": "sk-g",
                        "apiFormat": "gemini"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models_gemini.status(), StatusCode::OK);
    assert_eq!(
        read_json(models_gemini).await["data"]["models"][0]["id"],
        "gemini-2.5-flash"
    );

    let req_urls = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/request-urls")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "baseUrl": "https://api.example.invalid",
                        "apiFormat": "openai",
                        "protocols": ["chat"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(req_urls.status(), StatusCode::OK);
    let urls_json = read_json(req_urls).await;
    assert_eq!(urls_json["data"]["catalog"], "https://api.example.invalid/v1/models");
    assert_eq!(
        urls_json["data"]["text"]["chat"],
        "https://api.example.invalid/v1/chat/completions"
    );

    // 5. 3-step chunked upload + Range 206 download
    let content = b"0123456789abcdef";
    let start_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/resources/uploads")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "fileName": "clip.txt",
                        "kind": "document",
                        "size": content.len()
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let start_json = read_json(start_resp).await;
    let upload_id = start_json["data"]["uploadId"].as_str().unwrap().to_string();
    assert_eq!(start_json["data"]["chunkCount"], 1);

    let put_chunk = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/resources/uploads/{upload_id}/chunks/0"))
                .body(Body::from(content.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_chunk.status(), StatusCode::OK);

    let complete_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/resources/uploads/{upload_id}/complete"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(complete_resp.status(), StatusCode::OK);
    let resource_id = read_json(complete_resp).await["data"]["resource"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let range_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{resource_id}/content"))
                .header(header::RANGE, "bytes=0-4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    let range_bytes = axum::body::to_bytes(range_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&range_bytes[..], b"01234");

    // 6. GET /api/openapi.yaml
    let openapi_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/openapi.yaml")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(openapi_resp.status(), StatusCode::OK);
    assert!(openapi_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("application/yaml")));
    let yaml_bytes = axum::body::to_bytes(openapi_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&yaml_bytes).contains("openapi:"));

    // 7. GET /api/ops/external-writes + canvas.node.{create,update,delete} + optimistic lock
    let ext_writes = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/ops/external-writes")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ext_writes.status(), StatusCode::OK);
    let ew_json = read_json(ext_writes).await;
    assert_eq!(ew_json["data"]["writes"], json!([]));
    assert_eq!(ew_json["data"]["items"], json!([]));

    let canvas = repo::create_canvas_project(
        db.pool(),
        &ws.id,
        None,
        "节点操作画布".into(),
        r#"{"nodes":[],"connections":[]}"#.into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    let create_node = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.node.create")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "params": {
                            "canvasId": canvas.id,
                            "expectedRevision": 1,
                            "node": { "id": "node-a", "type": "text", "text": "v1" }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_node.status(), StatusCode::OK);
    assert_eq!(read_json(create_node).await["data"]["revision"], 2);

    // stale expectedRevision -> 409 Conflict
    let stale_update = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.node.update")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "params": {
                            "canvasId": canvas.id,
                            "expectedRevision": 1,
                            "nodeId": "node-a",
                            "patch": { "text": "stale" }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_update.status(), StatusCode::CONFLICT);

    let update_node = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.node.update")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "params": {
                            "canvasId": canvas.id,
                            "expectedRevision": 2,
                            "nodeId": "node-a",
                            "patch": { "text": "v2" }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update_node.status(), StatusCode::OK);
    let upd_json = read_json(update_node).await;
    assert_eq!(upd_json["data"]["revision"], 3);
    assert_eq!(upd_json["data"]["result"]["node"]["text"], "v2");

    let delete_node = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.node.delete")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "params": {
                            "canvasId": canvas.id,
                            "expectedRevision": 3,
                            "nodeId": "node-a"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(delete_node.status(), StatusCode::OK);
    assert_eq!(read_json(delete_node).await["data"]["revision"], 4);

    let unknown_op = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/still.unimplemented")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "params": {} }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_op.status(), StatusCode::NOT_IMPLEMENTED);

    // 8. GET /api/assistant/status
    let status_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/assistant/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_json = read_json(status_resp).await;
    assert_eq!(status_json["data"]["available"], false);
    assert_eq!(status_json["data"]["reason"],"model_not_configured");
    assert_eq!(status_json["data"]["runtime"], "rust-durable");
    assert!(status_json["data"].as_object().unwrap().contains_key("hostUrl"));

    mock_task.abort();
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn team_auth_gate_closed_registration_r2_and_assistant_skills() {
    use axum::{
        body::Bytes,
        extract::Path as AxumPath,
        http::HeaderMap,
        response::IntoResponse,
        routing::{post, put},
        Json, Router,
    };
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    let s3_store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let s3_put = Arc::clone(&s3_store);
    let s3_get = Arc::clone(&s3_store);
    let s3_del = Arc::clone(&s3_store);

    let mock_router = Router::new()
        .route(
            "/v1/ping",
            post(|headers: HeaderMap| async move {
                assert_eq!(
                    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
                    Some("Bearer upstream-provider-key")
                );
                Json(json!({ "ok": true }))
            }),
        )
        .route(
            "/{bucket}/{*key}",
            put(move |AxumPath((bucket, key)): AxumPath<(String, String)>, headers: HeaderMap, body: Bytes| {
                let st = Arc::clone(&s3_put);
                async move {
                    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
                    if !auth.starts_with("AWS4-HMAC-SHA256 ") {
                        return StatusCode::FORBIDDEN;
                    }
                    st.lock().unwrap().insert(format!("{bucket}/{key}"), body.to_vec());
                    StatusCode::OK
                }
            })
            .get(move |AxumPath((bucket, key)): AxumPath<(String, String)>| {
                let st = Arc::clone(&s3_get);
                async move {
                    match st.lock().unwrap().get(&format!("{bucket}/{key}")).cloned() {
                        Some(data) => (StatusCode::OK, data).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            })
            .delete(move |AxumPath((bucket, key)): AxumPath<(String, String)>| {
                let st = Arc::clone(&s3_del);
                async move {
                    st.lock().unwrap().remove(&format!("{bucket}/{key}"));
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let dir = std::env::temp_dir().join(format!("beeftv-api-sec-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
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
        security: SecurityConfig {
            require_auth: true,
            registration_enabled: false,
            relay_rpm: 120,
            upload_rpm: 60,
            login_rpm: 30,
        },
        rate_limiter: RateLimiter::new(),
    });

    // 1. Public allowlist works; protected APIs reject unauthenticated callers with 401
    let health = app
        .clone()
        .oneshot(Request::builder().uri("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    let unauth_canvas = app
        .clone()
        .oneshot(Request::builder().uri("/api/canvas-projects").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth_canvas.status(), StatusCode::UNAUTHORIZED);

    let unauth_relay = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/custom")
                .header(header::AUTHORIZATION, "Bearer upstream-provider-key")
                .header("x-canvas-upstream-url", format!("{mock_base}/v1/ping"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_relay.status(), StatusCode::UNAUTHORIZED);

    // 2. Closed registration still allows 1st Super Admin on empty DB; 2nd public register -> 403
    let first_reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/register")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-proto", "https")
                .body(Body::from(
                    json!({ "login": "admin", "displayName": "Admin", "password": "strongpassword1" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first_reg.status(), StatusCode::OK);
    let set_cookie = first_reg
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("Secure"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let admin_json = read_json(first_reg).await;
    assert_eq!(admin_json["data"]["user"]["isSuperAdmin"], true);
    let account_id = admin_json["data"]["user"]["id"].as_str().unwrap();

    let blocked_reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/register")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "login": "stranger", "password": "strongpassword2" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked_reg.status(), StatusCode::FORBIDDEN);

    // 3. Super Admin provisions 2nd user & generates 24h team invite code
    let provisioned = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/account/system-permissions/users")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(
                    json!({ "login": "editor1", "displayName": "Editor", "password": "editorpassword1" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(provisioned.status(), StatusCode::OK);

    let team_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/teams")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(json!({ "name": "小团队", "initialCredits": 100 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let team_id = read_json(team_resp).await["data"]["team"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let invite_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/team/teams/{team_id}/invites"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(json!({ "role": "member", "ttlHours": 24 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invite_resp.status(), StatusCode::OK);
    let invite_code = read_json(invite_resp).await["data"]["inviteCode"]
        .as_str()
        .unwrap()
        .to_string();

    let editor_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/account/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "login": "editor1", "password": "editorpassword1" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(editor_login.status(), StatusCode::OK);
    let editor_token = read_json(editor_login).await["data"]["session"]
        .as_str()
        .unwrap()
        .to_string();

    let join_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/team/join")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {editor_token}"))
                .body(Body::from(json!({ "inviteCode": invite_code }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(join_resp.status(), StatusCode::OK);

    // 4. Cookie auth passes /api/ai/custom without clashing with Authorization upstream key
    let relay_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/custom")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .header(header::AUTHORIZATION, "Bearer upstream-provider-key")
                .header("x-canvas-upstream-url", format!("{mock_base}/v1/ping"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(relay_ok.status(), StatusCode::OK);

    // 5. Cloudflare R2 config + connectivity test + chunked upload offload + 302 redirect + delete
    let r2_save = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings/reference-storage")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(
                    json!({
                        "enabled": true,
                        "endpoint": mock_base,
                        "bucket": "beeftv-test",
                        "region": "auto",
                        "accessKeyId": "r2-ak",
                        "secretAccessKey": "r2-sk",
                        "publicBaseURL": ""
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2_save.status(), StatusCode::OK);
    assert_eq!(read_json(r2_save).await["data"]["hasSecret"], true);

    let r2_test = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/settings/reference-storage/test")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2_test.status(), StatusCode::OK);

    let upload_start = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/resources/uploads")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(json!({ "fileName": "r2.txt", "kind": "document", "size": 5 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let uid = read_json(upload_start).await["data"]["uploadId"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/resources/uploads/{uid}/chunks/0"))
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from("hello"))
                .unwrap(),
        )
        .await
        .unwrap();
    let completed = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/resources/uploads/{uid}/complete"))
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(completed.status(), StatusCode::OK);
    let comp_json = read_json(completed).await;
    assert_eq!(comp_json["data"]["resource"]["provider"], "s3");
    let r2_res_id = comp_json["data"]["resource"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let redir = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{r2_res_id}/content"))
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redir.status(), StatusCode::FOUND);
    assert!(redir
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));

    let del_r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/resources/{r2_res_id}"))
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_r2.status(), StatusCode::OK);

    let app=assistant::authenticated(app,&dir,Some((&cookie_pair,account_id))).await;
    // 6. Assistant tools & pinned skill context routes
    let tools_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/assistant/tools")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tools_resp.status(), StatusCode::OK);
    assert!(read_json(tools_resp).await["data"]["tools"]
        .as_array()
        .unwrap()
        .len()
        >= 10);

    let sess_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/assistant/sessions")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(json!({ "title": "技能测试", "provider": "mock" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let sess_id = read_json(sess_resp).await["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let put_skills = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/assistant/sessions/{sess_id}/skills"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &cookie_pair)
                .header("x-dxtv-personal-account", account_id)
                .body(Body::from(json!({ "skillIds": ["skill-1"] }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_skills.status(), StatusCode::OK);
    assert_eq!(
        read_json(put_skills).await["data"]["skillIds"],
        json!(["skill-1"])
    );

    mock_task.abort();
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn frontend_pages_response_shapes_contract() {
    let dir = std::env::temp_dir().join(format!("beeftv-api-ui-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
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

    // 1. Plugins shape (must contain manifest.contributes.providers) + toggle
    let plugins_json = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/plugins").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    let first_plugin = &plugins_json["data"]["plugins"][0];
    assert!(first_plugin["manifest"]["contributes"]["providers"].is_array());
    assert!(first_plugin["manifest"]["permissions"].is_array());
    let pid = first_plugin["manifest"]["id"].as_str().unwrap().to_string();
    let disabled = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/plugins/{pid}/disable"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(disabled["data"]["state"]["effectiveEnabled"], false);

    // 2. Skills shape + market + assistant settings
    let skill_created = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/skills")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "skillName": "电影感调色", "description": "desc", "instruction": "冷色调" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let skill_id = skill_created["data"]["skill"]["skillId"].as_str().unwrap().to_string();
    let skills_list = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/skills").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert!(skills_list["data"]["skills"].is_array());
    assert!(skills_list["data"]["categories"].is_array());
    assert_eq!(skills_list["data"]["skills"][0]["skillId"], skill_id);
    let added = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/skills/added").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(added["data"]["skills"].as_array().unwrap().len(), 1);
    let mkt = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/skills/market/publish-plans").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(mkt["data"]["items"], json!([]));
    let app=assistant::authenticated(app,&dir,None).await;
    let aset = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/assistant/settings").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(aset["data"]["skillScriptAutoRun"], false);

    // 3. Assets shape + batch lookup
    let asset = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assets")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "kind": "image", "category": "character", "title": "女主" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let aid = asset["data"]["id"].as_str().unwrap().to_string();
    let assets_page = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/assets?page=1&pageSize=20").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert!(assets_page["data"]["assets"].is_array());
    assert!(assets_page["data"]["kindCounts"].is_object());
    assert_eq!(assets_page["data"]["total"], 1);
    let batch = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/assets/batch")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "ids": [aid] }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(batch["data"]["assets"].as_array().unwrap().len(), 1);

    // 4. Projects summary & detail shape
    let proj_created = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/projects")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "name": "短剧A" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let proj_id = proj_created["data"]["project"]["id"].as_str().unwrap().to_string();
    let proj_list = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/projects?page=1&pageSize=50").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(proj_list["data"]["projects"][0]["project"]["name"], "短剧A");
    assert_eq!(proj_list["data"]["projects"][0]["canvasCount"], 0);
    let proj_detail = read_json(
        app.clone()
            .oneshot(Request::builder().uri(format!("/api/projects/{proj_id}")).body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert!(proj_detail["data"]["canvasUnitLinks"].is_array());
    assert!(proj_detail["data"]["shots"].is_array());
    assert!(proj_detail["data"]["tasks"].is_array());

    // 5. Team entry + /api/teams/* management routes
    let entry = read_json(
        app.clone()
            .oneshot(Request::builder().uri("/api/team-entry").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(entry["data"]["enabled"], true);
    let team = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/teams")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "name": "剪辑组" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let tid = team["data"]["id"].as_str().unwrap().to_string();
    let inv = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/teams/{tid}/invitations"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "role": "editor", "hours": 24 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let inv_id = inv["data"]["invitation"]["id"].as_str().unwrap().to_string();
    assert!(!inv["data"]["code"].as_str().unwrap().is_empty());
    let revoked = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/teams/{tid}/invitations/{inv_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(revoked["data"]["revoked"], true);
    let granted = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/teams/{tid}/points/grants"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "amount": 500, "note": "初始化", "operationId": "grant-one", "expectedBalance": 0 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(granted["data"]["account"]["balance"], 500);
    let pts = read_json(
        app.clone()
            .oneshot(Request::builder().uri(format!("/api/teams/{tid}/points")).body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(pts["data"]["account"]["balance"], 500);
    assert_eq!(pts["data"]["events"].as_array().unwrap().len(), 1);

    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn frontend_canvas_video_and_text_tasks_call_real_upstream_and_encrypt_keys() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = sock.read(&mut tmp).await else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let content_len: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut tmp).await else { return };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let first_line = head.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");
                let authed = head
                    .to_ascii_lowercase()
                    .contains("authorization: bearer sk-super-secret-test");

                let resp = if !authed {
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 27\r\nConnection: close\r\n\r\n{\"error\":{\"message\":\"no\"}}".to_vec()
                } else if method == "POST" && path == "/v1/videos" {
                    let body = r#"{"id":"vid-e2e-1","status":"queued"}"#;
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
                } else if method == "GET" && path == "/v1/videos/vid-e2e-1" {
                    let body = r#"{"id":"vid-e2e-1","status":"completed"}"#;
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
                } else if method == "GET" && path == "/v1/videos/vid-e2e-1/content" {
                    let mp4 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
                    let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", mp4.len());
                    [hdr.as_bytes(), mp4.as_slice()].concat()
                } else if method == "POST" && path == "/v1/chat/completions" {
                    let body = r#"{"choices":[{"message":{"content":"REAL_OK"}}]}"#;
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
                } else {
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                };
                let _ = sock.write_all(&resp).await;
            });
        }
    });

    let dir = std::env::temp_dir().join(format!("beeftv-e2e-real-{}", Uuid::new_v4()));
    let db = Database::open(&beeftv_db::DbConfig::from_data_dir(&dir)).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = beeftv_db::repo::ensure_default_workspace(db.pool()).await.unwrap();
    let registry = PluginRegistry::with_builtins();
    let loaded = registry.load_from_dir("../../../plugin-packages");
    assert!(loaded > 0, "should load real plugin-packages manifests");
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&dir);
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        registry.clone(),
        2,
    );
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), ws.id.clone(), Some(worker.clone())));
    let app = build_router(AppState {
        db: db.clone(),
        workspace_id: ws.id.clone(),
        text_replay,
        storage,
        plugin_registry: registry,
        worker: worker.clone(),
        agent,
        security: beeftv_api::security::SecurityConfig::default(),
        rate_limiter: beeftv_api::security::RateLimiter::new(),
    });

    let vid_create = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/tasks")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "type": "canvas_video",
                            "operation": "text_to_video",
                            "prompt": "A static gray circle",
                            "model": "ch1::seedance-2.0-gz",
                            "input": {
                                "mode": "video",
                                "config": {
                                    "channelId": "ch1",
                                    "interfaceType": "newapi",
                                    "baseUrl": format!("http://{addr}/v1"),
                                    "apiKey": "sk-super-secret-test",
                                    "model": "seedance-2.0-gz",
                                    "videoSeconds": "4",
                                    "size": "16:9",
                                    "vquality": "720",
                                    "videoGenerateAudio": "false"
                                },
                                "referenceImages": [],
                                "referenceVideos": [],
                                "referenceAudios": []
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let vid_id = vid_create["data"]["id"].as_str().unwrap().to_string();
    assert!(!vid_create.to_string().contains("sk-super-secret-test"));
    assert!(!vid_create.to_string().contains("apiKeyEncrypted"));
    let stored_input = repo::get_task(db.pool(), &ws.id, &vid_id)
        .await.unwrap().unwrap().input_json;
    assert!(
        !stored_input.contains("sk-super-secret-test"),
        "plaintext apiKey must never be persisted in SQLite"
    );
    assert!(stored_input.contains("apiKeyEncrypted"));

    let txt_create = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/tasks")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "type": "canvas_text",
                            "operation": "text",
                            "prompt": "Reply with REAL_OK.",
                            "model": "ch1::gpt-6.1-sol",
                            "input": {
                                "mode": "text",
                                "config": {
                                    "channelId": "ch1",
                                    "baseUrl": format!("http://{addr}/v1"),
                                    "apiKey": "sk-super-secret-test",
                                    "model": "gpt-6.1-sol"
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let txt_id = txt_create["data"]["id"].as_str().unwrap().to_string();

    let mut vid_done = None;
    let mut txt_done = None;
    for _ in 0..80 {
        if vid_done.is_none() {
            let t = beeftv_db::repo::get_task(db.pool(), &ws.id, &vid_id).await.unwrap().unwrap();
            if t.status == "succeeded" || t.status == "failed" {
                vid_done = Some(t);
            }
        }
        if txt_done.is_none() {
            let t = beeftv_db::repo::get_task(db.pool(), &ws.id, &txt_id).await.unwrap().unwrap();
            if t.status == "succeeded" || t.status == "failed" {
                txt_done = Some(t);
            }
        }
        if vid_done.is_some() && txt_done.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let vid_task = vid_done.expect("video task should finish");
    assert_eq!(vid_task.status, "succeeded", "video error: {}", vid_task.error);
    let vid_res: Value = serde_json::from_str(&vid_task.result_json).unwrap();
    assert_eq!(vid_res["mode"], "video");
    assert!(vid_res["video"]["storageKey"].as_str().unwrap().starts_with("resource:"));

    let txt_task = txt_done.expect("text task should finish");
    assert_eq!(txt_task.status, "succeeded", "text error: {}", txt_task.error);
    let txt_res: Value = serde_json::from_str(&txt_task.result_json).unwrap();
    assert_eq!(txt_res["mode"], "text");
    assert_eq!(txt_res["text"], "REAL_OK");

    server.abort();
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn resources_multipart_upload_envelope_and_r2_proxy() {
    use axum::{
        body::Bytes,
        extract::Path as AxumPath,
        http::HeaderMap,
        response::IntoResponse,
        routing::put,
        Router,
    };
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    let s3_store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let s3_put = Arc::clone(&s3_store);
    let s3_get = Arc::clone(&s3_store);
    let s3_del = Arc::clone(&s3_store);

    let mock_router = Router::new().route(
        "/{bucket}/{*key}",
        put(
            move |AxumPath((bucket, key)): AxumPath<(String, String)>, body: Bytes| {
                let st = Arc::clone(&s3_put);
                async move {
                    st.lock()
                        .unwrap()
                        .insert(format!("{bucket}/{key}"), body.to_vec());
                    StatusCode::OK
                }
            },
        )
        .get(
            move |AxumPath((bucket, key)): AxumPath<(String, String)>, headers: HeaderMap| {
                let st = Arc::clone(&s3_get);
                async move {
                    let Some(data) = st.lock().unwrap().get(&format!("{bucket}/{key}")).cloned()
                    else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && range == "bytes=0-3"
                    {
                        let slice = data[..data.len().min(4)].to_vec();
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                                (
                                    header::CONTENT_RANGE,
                                    format!("bytes 0-{}/{}", slice.len() - 1, data.len()),
                                ),
                            ],
                            slice,
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/png")],
                        data,
                    )
                        .into_response()
                }
            },
        )
        .delete(
            move |AxumPath((bucket, key)): AxumPath<(String, String)>| {
                let st = Arc::clone(&s3_del);
                async move {
                    st.lock().unwrap().remove(&format!("{bucket}/{key}"));
                    StatusCode::NO_CONTENT
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let dir = std::env::temp_dir().join(format!("beeftv-api-res-proxy-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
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

    let r2_save = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings/reference-storage")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "enabled": true,
                        "endpoint": mock_base,
                        "bucket": "beeftv-proxy-test",
                        "region": "auto",
                        "accessKeyId": "r2-ak",
                        "secretAccessKey": "r2-sk",
                        "publicBaseURL": ""
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2_save.status(), StatusCode::OK);

    // Put metadata text fields BEFORE the file part to guard against field-order regressions.
    let file_bytes: Vec<u8> = b"PNG-BYTES-FOR-PROXY-CHECK".to_vec();
    let boundary = "----beeftv-test-boundary";
    let mut body = Vec::new();
    for (name, val) in [("kind", "image"), ("width", "640"), ("height", "360")] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"ref.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let upload_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/resources")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload_resp.status(), StatusCode::OK);
    let upload_json = read_json(upload_resp).await;
    let res_obj = &upload_json["data"]["resource"];
    let res_id = res_obj["id"].as_str().expect("resource id").to_string();
    assert_eq!(res_obj["width"], 640);
    assert_eq!(res_obj["height"], 360);
    assert_eq!(res_obj["provider"], "s3");

    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_json = read_json(get_resp).await;
    assert_eq!(get_json["data"]["resource"]["id"], res_id);

    // proxy=1 streams bytes directly with 200 OK instead of 302 redirect.
    let proxy_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}/file?proxy=1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_resp.status(), StatusCode::OK);
    let proxy_bytes = axum::body::to_bytes(proxy_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&proxy_bytes[..], &file_bytes[..]);

    // proxy=1 forwards Range header and preserves 206 Partial Content.
    let range_proxy_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}/file?proxy=1"))
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_proxy_resp.status(), StatusCode::PARTIAL_CONTENT);
    let range_proxy_bytes = axum::body::to_bytes(range_proxy_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&range_proxy_bytes[..], &file_bytes[..4]);

    // Private-bucket images stream directly (200 OK) even without proxy=1 to avoid CORS failures.
    let img_content_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}/content"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(img_content_resp.status(), StatusCode::OK);
    let img_content_bytes = axum::body::to_bytes(img_content_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&img_content_bytes[..], &file_bytes[..]);

    // Video resources in private buckets still redirect (302 Found) unless proxy=1 or Sec-Fetch-Mode: cors.
    let vid_boundary = "----beeftv-test-vid-boundary";
    let vid_bytes: Vec<u8> = b"MP4-BYTES-FOR-REDIRECT".to_vec();
    let mut vid_body = Vec::new();
    vid_body.extend_from_slice(
        format!(
            "--{vid_boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nvideo\r\n--{vid_boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.mp4\"\r\nContent-Type: video/mp4\r\n\r\n"
        )
        .as_bytes(),
    );
    vid_body.extend_from_slice(&vid_bytes);
    vid_body.extend_from_slice(format!("\r\n--{vid_boundary}--\r\n").as_bytes());
    let vid_upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/resources")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={vid_boundary}"),
                )
                .body(Body::from(vid_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vid_upload.status(), StatusCode::OK);
    let vid_id = read_json(vid_upload).await["data"]["resource"]["id"]
        .as_str()
        .expect("video resource id")
        .to_string();

    let redir_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{vid_id}/content"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redir_resp.status(), StatusCode::FOUND);

    let cors_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{vid_id}/content"))
                .header("sec-fetch-mode", "cors")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cors_resp.status(), StatusCode::OK);

    let boot_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/workspace/bootstrap")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(boot_resp.status(), StatusCode::OK);
    let boot_json = read_json(boot_resp).await;
    assert_eq!(boot_json["data"]["capabilities"]["backendResources"], true);

    mock_task.abort();
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ops_canvas_task_bind_applies_video_result_and_is_idempotent() {
    let dir = std::env::temp_dir().join(format!("beeftv-api-task-bind-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

    let res_row = repo::create_resource(
        db.pool(),
        &ws.id,
        repo::CreateResourceInput {
            id: None,
            kind: "video".into(),
            provider: "s3".into(),
            object_key: "beeftv/resources/ws/vid-1.mp4".into(),
            public_url: String::new(),
            mime_type: "video/mp4".into(),
            size: 2_611_445,
            width: 720,
            height: 1280,
            duration_ms: 4096,
            etag: "etag-vid".into(),
        },
    )
    .await
    .unwrap();

    let task = repo::create_task(
        db.pool(),
        &ws.id,
        repo::CreateTaskInput {
            project_id: String::new(),
            client_operation_id: Some("op-bind-vid-1".into()),
            task_type: "canvas_video".into(),
            prompt: "test video".into(),
            operation: "video".into(),
            provider: String::new(),
            model: "ch::seedance-2.0-standard-multi".into(),
            input_json: "{}".into(),
        },
    )
    .await
    .unwrap();

    let result_json = json!({
        "mode": "video",
        "model": "ch::seedance-2.0-standard-multi",
        "outputs": [{
            "durationMs": 4096,
            "height": 1280,
            "kind": "video",
            "mimeType": "video/mp4",
            "resourceId": res_row.id,
            "url": format!("/api/resources/{}/content", res_row.id),
            "width": 720
        }],
        "provider": "",
        "providerRequestId": "task_real_123",
        "video": {
            "dataUrl": "",
            "durationMs": 4096,
            "height": 1280,
            "mimeType": "video/mp4",
            "storageKey": format!("resource:{}", res_row.id),
            "url": format!("/api/resources/{}/content", res_row.id),
            "width": 720
        }
    })
    .to_string();
    let claimed = repo::claim_next_queued_task(db.pool())
        .await
        .unwrap()
        .expect("task should be claimed");
    assert_eq!(claimed.id, task.id);
    assert!(repo::complete_task_succeeded(db.pool(), &task.id, &result_json, "")
        .await
        .unwrap());

    let canvas = repo::create_canvas_project(
        db.pool(),
        &ws.id,
        None,
        "绑定测试画布".into(),
        json!({
            "nodes": [{
                "id": "video-node-1",
                "type": "video",
                "metadata": {
                    "status": "failed",
                    "errorDetails": "生成结果已保留，还没放回画布",
                    "generationErrorCode": "result_apply_failed",
                    "taskId": task.id
                }
            }],
            "connections": []
        })
        .to_string(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();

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

    let op_id = format!("attach-node:{}:video-node-1:0", task.id);
    let bind_body = json!({
        "opId": op_id,
        "params": {
            "canvasId": canvas.id,
            "taskId": task.id,
            "nodeId": "video-node-1",
            "outputIndex": 0
        }
    });

    let first_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.task.bind")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(bind_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first_resp.status(), StatusCode::OK);
    let first_json = read_json(first_resp).await;
    let first_res = &first_json["data"]["result"];
    assert_eq!(first_res["bindingStatus"], "bound");
    assert_eq!(first_res["applied"], true);
    assert_eq!(first_res["alreadyBound"], false);
    let bound_rev = first_res["revision"].as_i64().unwrap();
    assert!(bound_rev >= 2);
    let expected_sk = format!("resource:{}", res_row.id);
    let expected_content = format!("/api/resources/{}/file", res_row.id);
    assert_eq!(first_res["storageKey"], expected_sk);
    assert_eq!(first_res["content"], expected_content);
    assert_eq!(first_res["canvas"]["id"], canvas.id);
    let meta = &first_res["canvas"]["nodes"][0]["metadata"];
    assert_eq!(meta["status"], "success");
    assert_eq!(meta["storageKey"], expected_sk);
    assert_eq!(meta["content"], expected_content);
    assert_eq!(meta["naturalWidth"], 720);
    assert_eq!(meta["naturalHeight"], 1280);
    assert_eq!(meta["durationMs"], 4096);
    assert_eq!(meta["bytes"], 2_611_445);
    assert!(meta.get("errorDetails").is_none());
    assert!(meta.get("generationErrorCode").is_none());

    // Second bind with the same opId is idempotent and keeps revision unchanged.
    let second_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.task.bind")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(bind_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second_resp.status(), StatusCode::OK);
    let second_json = read_json(second_resp).await;
    assert_eq!(second_json["data"]["result"]["alreadyBound"], true);
    assert_eq!(second_json["data"]["result"]["revision"], bound_rev);

    // Missing node reports bindingStatus="deleted".
    let deleted_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ops/canvas.task.bind")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "opId": format!("attach-node:{}:deleted-node:0", task.id),
                        "params": {
                            "canvasId": canvas.id,
                            "taskId": task.id,
                            "nodeId": "deleted-node",
                            "outputIndex": 0
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted_resp.status(), StatusCode::OK);
    let deleted_json = read_json(deleted_resp).await;
    assert_eq!(deleted_json["data"]["result"]["bindingStatus"], "deleted");

    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
