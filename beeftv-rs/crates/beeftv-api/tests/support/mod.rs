use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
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
use tower::ServiceExt;
use uuid::Uuid;

pub async fn request(
    app: &Router,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if !token.is_empty() {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let body = if let Some(value) = body {
        req = req.header("content-type", "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    let response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let data =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| panic!("{path} {status}: expected JSON"));
    (status, data)
}

pub async fn account_app() -> (Router, String) {
    let app = workspace(true).await;
    let account = register(&app, "teamowner").await;
    (app, account)
}

pub async fn workspace(require_auth: bool) -> Router {
    let dir = std::env::temp_dir().join(format!("beeftv-team-api-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    router_for_db(require_auth, db).await
}

pub async fn router_for_db(require_auth: bool, db: Database) -> Router {
    let workspace_id = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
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
    let agent = AgentRuntime::new(WorkspaceOps::new(
        db.clone(),
        workspace_id.clone(),
        Some(worker.clone()),
    ));
    build_router(AppState {
        db,
        workspace_id,
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig {
            require_auth,
            ..SecurityConfig::default()
        },
        rate_limiter: RateLimiter::new(),
    })
}

pub async fn register(app: &Router, login: &str) -> String {
    let (status, res) = request(
        app,
        Method::POST,
        "/api/team/register",
        "",
        Some(json!({
            "login":login, "displayName":login, "password":Uuid::new_v4().to_string()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    res["data"]["session"].as_str().unwrap().to_owned()
}

pub async fn create_team(app: &Router, account: &str, name: &str) -> String {
    let (status, res) = request(
        app,
        Method::POST,
        "/api/team/account/teams",
        account,
        Some(json!({"name":name})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    res["data"]["session"].as_str().unwrap().to_owned()
}

pub async fn team_app() -> (Router, String) {
    let (app, account) = account_app().await;
    let member = create_team(&app, &account, "制作团队").await;
    (app, member)
}
