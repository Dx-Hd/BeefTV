#[allow(dead_code)]
mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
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
use std::{fs, path::PathBuf};
use support::{create_team, register, request};
use tower::ServiceExt;
use uuid::Uuid;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        for _ in 0..10 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
}
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("features-appearance-{}", Uuid::new_v4())))
    }
    async fn open(&self) -> Database {
        let db = Database::open(&DbConfig::from_data_dir(&self.0))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        db
    }
}

fn state(db: &Database, user: &str) -> AppState {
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
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), user.into(), None));
    AppState {
        db: db.clone(),
        workspace_id: user.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    }
}

const PUBLIC: &str = "/api/public/appearance";
const ADMIN: &str = "/api/appearance";

async fn app(db: &Database) -> (Router, String, String, String) {
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let mut settings = state(db, &workspace);
    settings.security.require_auth = true;
    let app = build_router(settings);
    let admin = register(&app, "feature-owner").await;
    let user = register(&app, "feature-reader").await;
    (app, workspace, admin, user)
}
async fn media(db: &Database, workspace: &str, mime: &str, content: &[u8]) -> String {
    let id = Uuid::new_v4().to_string();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
    let output = storage
        .put_bytes(workspace, &id, Some("brand.png"), Some(mime), content)
        .await
        .unwrap();
    let stored = repo::create_resource(
        db.pool(),
        workspace,
        repo::CreateResourceInput {
            id: Some(id.clone()),
            kind: if mime.starts_with("video/") {
                "video"
            } else {
                "image"
            }
            .into(),
            provider: "local".into(),
            object_key: output.object_key,
            public_url: String::new(),
            mime_type: mime.into(),
            size: output.size,
            width: 1,
            height: 1,
            duration_ms: 0,
            etag: output.etag,
        },
    )
    .await
    .unwrap();
    assert_eq!(stored.id, id);
    id
}
async fn get(app: &Router, path: &str, token: &str) -> Value {
    let (status, v) = request(app, Method::GET, path, token, None).await;
    assert_eq!(status, 200, "{path} {v}");
    assert_eq!(v["code"], 0);
    v["data"].clone()
}
async fn raw(
    app: &Router,
    method: Method,
    path: &str,
    range: &str,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(path);
    if !range.is_empty() {
        req = req.header(header::RANGE, range)
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (head, body) = response.into_parts();
    (
        head.status,
        head.headers,
        to_bytes(body, 2 << 20).await.unwrap().to_vec(),
    )
}
fn png() -> Vec<u8> {
    STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap()
}

#[tokio::test]
async fn only_selected_slots_survive_public_projection_and_resource_visibility() {
    let temp = Temp::new();
    let db = temp.open().await;
    let (app, owner, admin, reader) = app(&db).await;
    let initial = get(&app, PUBLIC, "").await;
    assert_eq!(initial["appearance"]["configured"], false);
    assert_eq!(initial["appearance"]["revision"], "builtin");
    assert_eq!(initial["appearance"]["activeSkin"]["id"], "classic");
    assert_eq!(
        request(&app, Method::GET, ADMIN, &reader, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &app,
            Method::PUT,
            ADMIN,
            &reader,
            Some(json!({"brandName":"Denied"}))
        )
        .await
        .0,
        403
    );
    assert_eq!(
        raw(&app, Method::GET, &format!("{PUBLIC}/assets/logo"), "")
            .await
            .0,
        404
    );
    let bytes = png();
    let logo = media(&db, &owner, "image/png", &bytes).await;
    let secret = media(&db, &owner, "image/png", &bytes).await;
    let foreign = media(&db, "a-team", "image/png", &bytes).await;
    let fake = media(&db, &owner, "image/png", b"<html>not an image</html>").await;
    let bad_video = media(&db, &owner, "video/mp4", b"nopeftypisom").await;
    for bad in [
        json!({"logoResourceId":foreign}),
        json!({"authVideoResourceId":logo}),
        json!({"authVideoResourceId":bad_video}),
        json!({"darkLogoResourceId":fake}),
        json!({"logoUrl":"https://example.org/forbidden"}),
        json!({"brandSlug":"../evil"}),
        json!({"skinThemes":[{"id":"mine","tokens":{"light":{"primary":"url(https://example.org/)"}}}]}),
        json!({"skinThemes":[{"id":"mine","tokens":{"components":{"buttonRadius":10000}}}]}),
    ] {
        let (status, reply) = request(&app, Method::PUT, ADMIN, &admin, Some(bad)).await;
        assert_eq!(status, 400, "{reply}");
    }
    let set = json!({"brandName":"  片场  ","brandSlug":"Demo-Studio","darkLogoResourceId":logo,
        "skinId":"film","skinThemes":[{"id":"film","name":"工作室","tokens":{"dark":{"primary":"#AB12CC"},"components":{"buttonRadius":8}}}],
        "icpFilingEnabled":true,"seoTitle":"我的\n片场"});
    let (status, reply) = request(&app, Method::PUT, ADMIN, &admin, Some(set)).await;
    assert_eq!(status, 200, "{reply}");
    let data = get(&app, PUBLIC, "").await;
    let value = &data["appearance"];
    assert_eq!(get(&app, PUBLIC, &reader).await, data);
    assert_eq!(value["configured"], true);
    assert_eq!(value["brandName"], "片场");
    assert_eq!(value["brandSlug"], "demo-studio");
    assert_eq!(value["seoTitle"], "我的 片场");
    assert_eq!(value["icpFilingEnabled"], false);
    assert_eq!(value["activeSkin"]["tokens"]["dark"]["primary"], "#ab12cc");
    assert_eq!(
        value["activeSkin"]["tokens"]["components"]["buttonRadius"],
        8
    );
    assert_eq!(value["logoConfigured"], true);
    assert_eq!(value["darkLogoConfigured"], true);
    assert_eq!(value["logoUrl"], value["darkLogoUrl"]);
    assert!(!data.to_string().contains(&logo));
    assert!(value.get("skinThemes").is_none());
    assert!(value.get("updatedBy").is_none());
    let url = value["logoUrl"].as_str().unwrap();
    assert!(url.starts_with("/api/public/appearance/assets/logo-dark?v="));
    let (status, head, body) = raw(&app, Method::GET, url, "bytes=2-5").await;
    assert_eq!(status, 206);
    assert_eq!(body, &bytes[2..6]);
    assert_eq!(head[header::CONTENT_TYPE], "image/png");
    assert_eq!(head[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(head[header::REFERRER_POLICY], "no-referrer");
    assert!(
        head[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    assert!(!format!("{head:?}").contains(&logo));
    let conditional = Request::get(url)
        .header(header::IF_NONE_MATCH, &head[header::ETAG])
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(conditional).await.unwrap().status(),
        304
    );
    assert_eq!(raw(&app, Method::HEAD, url, "").await.0, 200);
    let (status, head, body) = raw(
        &app,
        Method::GET,
        &format!("{PUBLIC}/assets/logo-dark?v=old"),
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, bytes);
    assert_eq!(head[header::CACHE_CONTROL], "public, no-cache");
    assert_eq!(raw(&app, Method::GET, url, "bytes=9999-10000").await.0, 416);
    assert!(
        !raw(&app, Method::GET, &format!("{PUBLIC}/assets/{secret}"), "")
            .await
            .0
            .is_success()
    );
    assert!(
        !raw(
            &app,
            Method::GET,
            &format!("/api/resources/{logo}/content"),
            ""
        )
        .await
        .0
        .is_success()
    );
    let (status, denied) = request(
        &app,
        Method::DELETE,
        &format!("/api/resources/{logo}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(status, 409, "{denied}");
    assert!(
        denied["details"]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["entityType"] == "appearance" && r["entityId"] == "logo-dark")
    );
    let id = get(&app, "/api/team/account/me", &reader).await["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let former = get(&app, "/api/team/account/me", &admin).await["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let transfer = format!("/api/team/account/system-permissions/{id}");
    assert_eq!(
        request(
            &app,
            Method::PATCH,
            &transfer,
            &admin,
            Some(json!({"transferSuperAdmin":true}))
        )
        .await
        .0,
        200
    );
    assert_eq!(
        request(&app, Method::PUT, ADMIN, &admin, Some(json!({})))
            .await
            .0,
        403
    );
    // 已进入保存流程的旧管理员也要在落库事务中再次通过授权。
    assert!(
        beeftv_db::repo_features::save_appearance(
            db.pool(),
            &owner,
            &former,
            &json!({}),
            true,
            true,
            &[]
        )
        .await
        .is_err()
    );
    assert_eq!(get(&app, PUBLIC, "").await, data);
    assert_eq!(
        request(
            &app,
            Method::PUT,
            ADMIN,
            &reader,
            Some(json!({"logoResourceId":secret}))
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request(
            &app,
            Method::PUT,
            ADMIN,
            &reader,
            Some(json!({"darkLogoResourceId":logo,"brandName":"编辑"}))
        )
        .await
        .0,
        200
    );
    let ready = repo::get_resource(db.pool(), &owner, &logo)
        .await
        .unwrap()
        .unwrap();
    LocalResourceStore::from_data_dir(db.data_dir())
        .delete_object(&ready.object_key)
        .await
        .unwrap();
    assert_eq!(
        get(&app, PUBLIC, "").await["appearance"]["logoConfigured"],
        false
    );
    assert_eq!(raw(&app, Method::GET, url, "").await.0, 404);
    assert_eq!(
        request(&app, Method::PUT, ADMIN, &reader, Some(json!({})))
            .await
            .0,
        200
    );
    assert!(
        repo::find_resource_references(db.pool(), &owner, &logo)
            .await
            .unwrap()
            .is_empty()
    );
    db.pool().close().await;
}

#[test]
fn shared_switches_respect_personal_workspace_and_do_not_extend_admin_rights() {
    let temp = Temp::new();
    // 独立工作区有自己的连接池。先停止其运行时，再清理临时 SQLite。
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(check_switches(&temp));
}

#[tokio::test]
async fn style_resource_locks_preserve_real_references_without_treating_prompt_text_as_links() {
    let temp = Temp::new();
    let db = temp.open().await;
    let (app, owner, token, _) = app(&db).await;
    let cover = media(&db, &owner, "image/png", &png()).await;
    let reference = media(&db, &owner, "image/png", &png()).await;
    let ordinary = media(&db, &owner, "image/png", &png()).await;
    let doc = json!({"schemaVersion":1,"presetId":"ink","revision":1,"source":"builtin","title":"参考素材","prompt":ordinary,
        "coverUrl":format!("/api/resources/{cover}/content"),"assets":[{"id":"reference","title":"场景","provider":"user","kind":"reference",
            "status":"validated","referenceResourceIds":[format!(" {reference} ")]}]});
    let profile = json!({"profileJson":doc.to_string()});
    let (status, _) = request(
        &app,
        Method::POST,
        "/api/style-profiles",
        &token,
        Some(profile),
    )
    .await;
    assert_eq!(status, 200);
    for id in [&cover, &reference] {
        let (status, denied) = request(
            &app,
            Method::DELETE,
            &format!("/api/resources/{id}"),
            &token,
            None,
        )
        .await;
        assert_eq!(status, 409);
        assert!(
            denied["details"]["references"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["entityType"] == "style_profile")
        );
    }
    assert_eq!(
        request(
            &app,
            Method::DELETE,
            &format!("/api/resources/{ordinary}"),
            &token,
            None
        )
        .await
        .0,
        200
    );
    let asset = media(&db, &owner, "image/png", &png()).await;
    let mut next = doc;
    next["coverUrl"] = json!(format!("/api/resources/{asset}/file"));
    let target = format!("/api/resources/{asset}");
    let (saved, removed) = tokio::join!(
        request(
            &app,
            Method::POST,
            "/api/style-profiles",
            &token,
            Some(json!({"profileJson":next.to_string()}))
        ),
        request(&app, Method::DELETE, &target, &token, None)
    );
    assert!(matches!(
        (saved.0.as_u16(), removed.0.as_u16()),
        (200, 409) | (400, 200)
    ));
}

async fn check_switches(temp: &Temp) {
    let db = temp.open().await;
    let (app, workspace, admin, reader) = app(&db).await;
    assert_eq!(
        request(&app, Method::GET, "/api/features", "", None)
            .await
            .0,
        401
    );
    let initial = get(&app, "/api/features", &reader).await;
    assert_eq!(initial["features"]["configured"], false);
    assert_eq!(initial["features"]["shortDramaEnabled"], true);
    assert_eq!(initial["features"]["frontendModelsEnabled"], false);
    let switches = json!({"shortDramaEnabled":false,"pluginCenterEnabled":false,"customChannelsEnabled":false,
        "timelineTranscriptionEnabled":false,"systemPluginsVisibleToUsers":false});
    repo::put_system_setting(
        db.pool(),
        "feature_availability",
        &switches.to_string(),
        "site-owner",
    )
    .await
    .unwrap();
    let boot = get(&app, "/api/workspace/bootstrap", &reader).await;
    assert_eq!(
        boot["runtimeLimits"],
        json!({"activeTaskLimit":1, "resourceUploadMB":512, "recycleBinRetentionDays":0})
    );
    let primary = get(&app, "/api/workspace/bootstrap", &admin).await;
    assert_eq!(primary["runtimeLimits"], boot["runtimeLimits"]);
    assert_ne!(boot["workspace"]["id"], workspace);
    assert_eq!(boot["profile"], "local");
    assert_eq!(boot["storageMode"], "local");
    assert_eq!(
        boot["features"],
        get(&app, "/api/features", &reader).await["features"]
    );
    assert_eq!(boot["features"]["pluginCenterEnabled"], false);
    assert_eq!(boot["features"]["timelineTranscriptionEnabled"], false);
    assert_eq!(boot["features"]["taskCenterEnabled"], true);
    assert!(boot["features"].get("updatedBy").is_none());
    assert_eq!(boot["capabilities"]["providerCalls"], false);
    for (method, path) in [
        (Method::GET, "/api/projects"),
        (Method::GET, "/api/style-profiles"),
        (Method::POST, "/api/ai/models"),
        (Method::GET, "/api/plugins"),
        (Method::POST, "/api/timeline/transcriptions"),
    ] {
        let (status, msg) = request(&app, method, path, &reader, Some(json!({}))).await;
        assert_eq!(status, 403, "{path} {msg}");
    }
    // 自定义模型中转的 Authorization 是上游凭据，站点使用独立的会话头。
    let relay = Request::builder()
        .method(Method::POST)
        .uri("/api/ai/custom")
        .header(beeftv_api::security::SESSION_HEADER_NAME, &reader)
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(relay).await.unwrap().status(), 403);
    for path in [
        "/api/plugins/status",
        "/api/plugins/catalog",
        "/api/plugins/packages/enabled",
    ] {
        get(&app, path, &reader).await;
    }
    assert_eq!(
        get(&app, "/api/features", &admin).await["features"]["updatedBy"],
        "site-owner"
    );
    let privileged = get(&app, "/api/plugins", &admin).await;
    let id = privileged["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["management"]["builtInInterface"] == true)
        .unwrap()["manifest"]["id"]
        .as_str()
        .unwrap();
    get(&app, "/api/assistant/status", &reader).await;
    let member = create_team(&app, &admin, "测试团队").await;
    get(&app, "/api/team/me", &member).await;
    assert_eq!(
        request(&app, Method::GET, "/api/features", &member, None)
            .await
            .0,
        401
    );
    repo::put_system_setting(db.pool(), "feature_availability", "{}", "site-owner")
        .await
        .unwrap();
    get(&app, "/api/projects", &reader).await;
    let private = get(&app, "/api/plugins", &reader).await;
    assert!(
        !private["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["manifest"]["id"] == id)
    );
    repo::put_system_setting(
        db.pool(),
        "feature_availability",
        r#"{"systemPluginsVisibleToUsers":true}"#,
        "site-owner",
    )
    .await
    .unwrap();
    assert_eq!(
        get(&app, "/api/features", &reader).await["features"]["systemPluginsVisibleToUsers"],
        true
    );
    let extra = get(&app, "/api/plugins", &reader).await;
    let listed = extra["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["manifest"]["id"] == id)
        .unwrap();
    assert_eq!(listed["manifest"]["trusted"], false);
    assert!(
        listed["manifest"]["permissions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        listed["manifest"]["contributes"]["providers"][0]
            .get("create")
            .is_none()
    );
    assert!(listed["manifest"].get("configuration").is_none());
    assert!(listed.get("packageSpec").is_none());
    assert_eq!(
        request(
            &app,
            Method::GET,
            &format!("/api/plugins/{id}/package"),
            &reader,
            None
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request(
            &app,
            Method::DELETE,
            &format!("/api/plugins/{id}"),
            &reader,
            None
        )
        .await
        .0,
        403
    );
    repo::put_system_setting(
        db.pool(),
        "feature_availability",
        r#"{"shortDramaEnabled":"invalid"}"#,
        "site-owner",
    )
    .await
    .unwrap();
    assert_eq!(
        request(&app, Method::GET, "/api/features", &reader, None)
            .await
            .0,
        500
    );
    assert_eq!(
        request(&app, Method::GET, "/api/projects", &reader, None)
            .await
            .0,
        500
    );
    get(&app, "/api/team/account/me", &reader).await;
    repo::put_system_setting(db.pool(), "appearance", "{", "site-owner")
        .await
        .unwrap();
    assert_eq!(request(&app, Method::GET, PUBLIC, "", None).await.0, 500);
    get(&app, "/api/health/live", "").await;
    drop(app);
    db.pool().close().await;
}

#[path = "features_appearance/storage.rs"]
mod storage;
