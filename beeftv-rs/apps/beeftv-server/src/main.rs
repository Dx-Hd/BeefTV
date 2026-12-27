//! 本地工作区 HTTP 服务入口：1:1 替代 `backend/cmd/server`。
//!
//! 沿用既有环境变量：`CANVAS_BACKEND_DATA_DIR`、`CANVAS_BACKEND_PORT`（默认 8080），
//! 并自动托管前端界面：若检测到 `CANVAS_WEB_DIST_DIR/index.html`（默认 `../web/dist`）则直接托管静态前端，
//! 否则自动提供内置的 `beeftv-web` 交互式工作台界面。

mod object_backup;

use anyhow::Result;
use axum::{
    Router,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState,
    access::Account,
    build_application,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
#[cfg(test)]
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use clap::Parser;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower_http::services::ServeDir;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "beeftv-server", about = "BeefTV Rust local workspace server")]
struct Cli {
    /// 本地数据目录（默认读取 CANVAS_BACKEND_DATA_DIR）
    #[arg(long, env = "CANVAS_BACKEND_DATA_DIR", default_value = "../.local/project-workbench-debug")]
    data_dir: PathBuf,

    /// 只读取备份副本中的旧 S3 资源，校验并导出到新目录，不启动服务。
    #[arg(long)]
    archive_legacy_s3: Option<PathBuf>,

    /// 可选静态前端构建目录（存在 index.html 时优先托管，否则回退内置工作台 UI）
    #[arg(long, env = "CANVAS_WEB_DIST_DIR", default_value = "../web/dist")]
    web_dir: PathBuf,

    /// 官方声明式协议插件目录（默认读取 CANVAS_OFFICIAL_PLUGIN_DIR）
    #[arg(long, env = "CANVAS_OFFICIAL_PLUGIN_DIR", default_value = "../plugin-packages")]
    plugin_dir: PathBuf,

    /// 监听地址
    #[arg(long, env = "CANVAS_BACKEND_HOST", default_value = "127.0.0.1")]
    host: String,

    /// 监听端口
    #[arg(long, env = "CANVAS_BACKEND_PORT", default_value_t = 8080)]
    port: u16,

    /// 后台任务 Worker 并发度
    #[arg(long, env = "CANVAS_TASK_CONCURRENCY", default_value_t = 4)]
    task_concurrency: usize,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    if let Some(target) = &cli.archive_legacy_s3 {
        let count = object_backup::archive(&cli.data_dir, target).await?;
        println!("Verified {count} remote objects");
        return Ok(());
    }
    let db = Database::open(&DbConfig::from_data_dir(&cli.data_dir)).await?;
    db.ensure_core_tables().await?;
    beeftv_core::model_config::load(db.data_dir())?;
    let workspace = repo::ensure_default_workspace(db.pool()).await?;
    let schema = db.schema_status().await?;

    let security = SecurityConfig::from_env();
    let require_auth = security.require_auth;
    let plugin_registry = beeftv_api::load_plugin_registry(
        &db, &workspace.id, require_auth, &cli.plugin_dir,
    ).await?;
    let external_plugins = plugin_registry.list_manifests().iter().filter(|p| !p.builtin).count();

    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&cli.data_dir);
    let spawn_worker = if require_auth {
        beeftv_tasks::worker::spawn_hosted_task_worker
    } else {
        spawn_task_worker
    };
    let worker = spawn_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        cli.task_concurrency,
    );
    let ops = WorkspaceOps::new(db.clone(), workspace.id.clone(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);

    if !require_auth {
        beeftv_ops::ensure_owner_token(db.data_dir())?;
    }
    let registration_enabled = security.registration_enabled;
    let workspace_id = workspace.id.clone();
    let api_router = build_application(AppState {
        db: db.clone(),
        workspace_id: workspace_id.clone(),
        text_replay,
        storage,
        plugin_registry,
        worker: worker.clone(),
        agent,
        security,
        rate_limiter: RateLimiter::new(),
    }).await?;

    let (app, ui_mode) = attach_web_ui(
        api_router,
        db.clone(),
        &workspace_id,
        &cli.web_dir,
        require_auth,
    );

    let addr: SocketAddr = format!("{}:{}", cli.host, cli.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(
        data_dir = %cli.data_dir.display(),
        workspace_id = %workspace_id,
        schema_current = schema.current,
        schema_expected = schema.expected,
        schema_ready = schema.ready,
        external_plugins,
        require_auth,
        registration_enabled,
        ui_mode,
        url = %format!("http://{addr}"),
        "beeftv-server ready — open url in browser"
    );

    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal(worker))
        .await?;
    Ok(())
}

async fn shutdown_signal(worker: beeftv_tasks::worker::TaskWorkerHandle) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received, stopping background task worker");
    worker.shutdown();
}

struct StaticWebContext {
    db: Database,
    index_html: PathBuf,
    team_html: Option<PathBuf>,
    require_auth: bool,
}

fn attach_web_ui(
    api_router: Router,
    db: Database,
    workspace_id: &str,
    web_dir: &Path,
    require_auth: bool,
) -> (Router, &'static str) {
    let index_html = web_dir.join("index.html");
    if index_html.is_file() {
        let team_html = web_dir.join("team.html");
        let web_ctx = Arc::new(StaticWebContext {
            db,
            index_html,
            team_html: team_html.is_file().then_some(team_html),
            require_auth,
        });
        let entry_routes = Router::new()
            .route(
                "/",
                get({
                    let ctx = Arc::clone(&web_ctx);
                    move |uri: Uri, headers: HeaderMap| serve_spa_index(ctx, uri, headers)
                }),
            )
            .route(
                "/index.html",
                get({
                    let ctx = Arc::clone(&web_ctx);
                    move |uri: Uri, headers: HeaderMap| serve_spa_index(ctx, uri, headers)
                }),
            )
            .route(
                "/team",
                get({
                    let ctx = Arc::clone(&web_ctx);
                    move |headers: HeaderMap| serve_team_entry(ctx, headers)
                }),
            )
            .route(
                "/team.html",
                get({
                    let ctx = Arc::clone(&web_ctx);
                    move |headers: HeaderMap| serve_team_entry(ctx, headers)
                }),
            );
        let spa_fallback = Router::new().fallback(get({
            let ctx = Arc::clone(&web_ctx);
            move |uri: Uri, headers: HeaderMap| async move {
                let last_seg = uri.path().rsplit('/').next().unwrap_or("");
                if last_seg.contains('.') {
                    return (StatusCode::NOT_FOUND, "Not Found").into_response();
                }
                serve_spa_index(ctx, uri, headers).await
            }
        }));
        // Use `.fallback(...)` instead of `.not_found_service(...)` so `ServeDir` preserves
        // `spa_fallback`'s actual status code (303 redirect to `/team` or 200 `index.html`).
        let static_service = ServeDir::new(web_dir)
            .append_index_html_on_directories(false)
            .fallback(spa_fallback);
        (
            api_router.merge(entry_routes).fallback_service(static_service),
            "static-dist",
        )
    } else {
        let shell_html = Arc::new(beeftv_web::render_shell_html(workspace_id));
        let fallback_router = api_router.fallback(move || {
            let html = Arc::clone(&shell_html);
            async move { Html((*html).clone()) }
        });
        (fallback_router, "builtin-workbench")
    }
}

async fn read_html_no_store(path: &Path) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Failed to read HTML").into_response(),
    }
}

async fn serve_team_entry(ctx: Arc<StaticWebContext>, headers: HeaderMap) -> Response {
    if let Some(ref team_html) = ctx.team_html {
        return read_html_no_store(team_html).await;
    }
    serve_spa_index(ctx, Uri::from_static("/"), headers).await
}

async fn serve_spa_index(ctx: Arc<StaticWebContext>, uri: Uri, headers: HeaderMap) -> Response {
    if !ctx.require_auth {
        return read_html_no_store(&ctx.index_html).await;
    }
    let account = match Account::from_headers(&ctx.db, &headers, false).await {
        Ok(account) => account,
        Err(err) if err.status != 401 || ctx.team_html.is_none() => {
            return beeftv_api::ApiError(err).into_response();
        }
        Err(_) => {
            return (
                StatusCode::SEE_OTHER,
                [
                    (header::LOCATION, HeaderValue::from_static("/team")),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                    (
                        header::SET_COOKIE,
                        HeaderValue::from_static(
                            "dxtv_team_session=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0",
                        ),
                    ),
                ],
            )
                .into_response();
        }
    };
    if url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .any(|(name, value)| name == "account" && value != account.id)
    {
        return (StatusCode::CONFLICT, "账号已切换，请返回账号页面重新进入").into_response();
    }
    let Ok(mut html) = tokio::fs::read_to_string(&ctx.index_html).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // 前端在导入任何持久化 store 之前读取身份并按 workspace.id 选择缓存。
    let id = account
        .id
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let mut meta = format!(r#"<meta name="dxtv-personal-account" content="{id}">"#);
    if uri.path() == "/system-settings" {
        let sections = ["channels", "points"]
            .into_iter()
            .filter(|s| account.permits(s))
            .collect::<Vec<_>>();
        if sections.is_empty() {
            return (StatusCode::FORBIDDEN, "当前账号无权管理系统配置").into_response();
        }
        meta.push_str(&format!(
            r#"<meta name="dxtv-system-config" content="{}">"#,
            sections.join(" ")
        ));
    } else if !account.is_admin {
        meta.push_str(r#"<meta name="dxtv-personal-workspace" content="true">"#);
    }
    if let Some(pos) = html.find("<head>") {
        html.insert_str(pos + 6, &meta);
    } else {
        html.insert_str(0, &meta);
    }
    (
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(html),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Method, Request},
    };
    use tower::ServiceExt as _;
    use uuid::Uuid;

    async fn read_text(resp: Response) -> String {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn spa_fallback_preserves_auth_redirect_static_assets_and_session_access() {
        let dir = std::env::temp_dir().join(format!("beeftv-server-spa-{}", Uuid::new_v4()));
        let data_dir = dir.join("data");
        let web_dir = dir.join("web");
        std::fs::create_dir_all(web_dir.join("static")).unwrap();
        std::fs::write(
            web_dir.join("index.html"),
            "<!doctype html><title>BeefTV Workbench</title>",
        )
        .unwrap();
        std::fs::write(
            web_dir.join("team.html"),
            "<!doctype html><title>DXTV Team</title>",
        )
        .unwrap();
        std::fs::write(
            web_dir.join("static").join("app.js"),
            "console.log('beeftv-static-ok');",
        )
        .unwrap();

        let db = Database::open(&DbConfig::from_data_dir(&data_dir))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

        let text_replay = TextReplayHub::new();
        let storage = LocalResourceStore::from_data_dir(&data_dir);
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

        let security = SecurityConfig {
            require_auth: true,
            registration_enabled: false,
            ..SecurityConfig::default()
        };
        let api_router = beeftv_api::build_router(AppState {
            db: db.clone(),
            workspace_id: ws.id.clone(),
            text_replay,
            storage,
            plugin_registry,
            worker: worker.clone(),
            agent,
            security,
            rate_limiter: RateLimiter::new(),
        });
        let (app, ui_mode) = attach_web_ui(api_router, db.clone(), &ws.id, &web_dir, true);
        assert_eq!(ui_mode, "static-dist");

        // (a) Unauthenticated and invalid-cookie requests to `/` and `/projects` return 303 -> `/team`
        for method in [Method::GET, Method::HEAD] {
            for path in ["/", "/projects"] {
                for cookie in [None, Some("dxtv_team_session=stale_invalid_cookie")] {
                    let mut builder = Request::builder().method(method.clone()).uri(path);
                    if let Some(c) = cookie {
                        builder = builder.header(header::COOKIE, c);
                    }
                    let resp = app
                        .clone()
                        .oneshot(builder.body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    assert_eq!(
                        resp.status(),
                        StatusCode::SEE_OTHER,
                        "expected 303 for {method} {path} (cookie={cookie:?})"
                    );
                    assert_eq!(
                        resp.headers()
                            .get(header::LOCATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("/team")
                    );
                    let set_cookie = resp
                        .headers()
                        .get(header::SET_COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert!(set_cookie.contains("dxtv_team_session=;"));
                    assert!(set_cookie.contains("Max-Age=0"));
                }
            }
        }

        // (b) `GET /team` returns 200 OK (`team.html`)
        let team_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/team")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(team_resp.status(), StatusCode::OK);
        assert!(read_text(team_resp).await.contains("DXTV Team"));

        // (c) `GET /static/app.js` returns 200 OK; `GET /static/missing.js` returns 404 Not Found
        let js_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/static/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(js_resp.status(), StatusCode::OK);
        assert!(read_text(js_resp).await.contains("beeftv-static-ok"));

        let missing_js = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/static/missing.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_js.status(), StatusCode::NOT_FOUND);

        // (d) Valid team user session in SQLite unlocks `GET /` and `GET /projects` -> 200 OK (`index.html`)
        let raw_token = "valid-session-token-for-spa-test";
        let secret_hash = beeftv_core::password::sha256_hex(raw_token);
        repo::register_team_user_with_session(
            db.pool(),
            "test_owner".to_string(),
            "Test Owner".to_string(),
            "pw_hash_placeholder".to_string(),
            secret_hash,
        )
        .await
        .unwrap();

        for path in ["/", "/projects"] {
            let authed_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri(path)
                        .header(header::COOKIE, format!("dxtv_team_session={raw_token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(authed_resp.status(), StatusCode::OK, "expected 200 for {path}");
            assert!(read_text(authed_resp).await.contains("BeefTV Workbench"));
        }

        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
