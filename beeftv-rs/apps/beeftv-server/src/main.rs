//! 本地工作区 HTTP 服务入口：1:1 替代 `backend/cmd/server`。
//!
//! 沿用既有环境变量：`CANVAS_BACKEND_DATA_DIR`、`CANVAS_BACKEND_PORT`（默认 8080），
//! 并自动托管前端界面：若检测到 `CANVAS_WEB_DIST_DIR/index.html`（默认 `../web/dist`）则直接托管静态前端，
//! 否则自动提供内置的 `beeftv-web` 交互式工作台界面。

use anyhow::Result;
use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    routing::get,
    Router,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    build_router,
    security::{has_valid_team_session, RateLimiter, SecurityConfig},
    AppState,
};
use beeftv_db::{repo, Database, DbConfig};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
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
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let cli = Cli::parse();
    let db = Database::open(&DbConfig::from_data_dir(&cli.data_dir)).await?;
    db.ensure_core_tables().await?;
    let workspace = repo::ensure_default_workspace(db.pool()).await?;
    let schema = db.schema_status().await?;

    let plugin_registry = PluginRegistry::with_builtins();
    let external_plugins = plugin_registry.load_from_dir(cli.data_dir.join("plugins"))
        + plugin_registry.load_from_dir(&cli.plugin_dir);

    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&cli.data_dir);
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        cli.task_concurrency,
    );
    let ops = WorkspaceOps::new(db.clone(), workspace.id.clone(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);

    let security = SecurityConfig::from_env();
    let require_auth = security.require_auth;
    let registration_enabled = security.registration_enabled;
    let workspace_id = workspace.id.clone();
    let api_router = build_router(AppState {
        db: db.clone(),
        workspace_id: workspace_id.clone(),
        text_replay,
        storage,
        plugin_registry,
        worker: worker.clone(),
        agent,
        security,
        rate_limiter: RateLimiter::new(),
    });

    let index_html = cli.web_dir.join("index.html");
    let (app, ui_mode) = if index_html.is_file() {
        let team_html = cli.web_dir.join("team.html");
        let web_ctx = Arc::new(StaticWebContext {
            db: db.clone(),
            index_html,
            team_html: team_html.is_file().then_some(team_html),
            require_auth,
        });
        let entry_routes = Router::new()
            .route(
                "/",
                get({
                    let ctx = Arc::clone(&web_ctx);
                    move |headers: HeaderMap| serve_spa_index(ctx, headers)
                }),
            )
            .route(
                "/index.html",
                get({
                    let ctx = Arc::clone(&web_ctx);
                    move |headers: HeaderMap| serve_spa_index(ctx, headers)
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
                serve_spa_index(ctx, headers).await
            }
        }));
        let static_service = ServeDir::new(&cli.web_dir)
            .append_index_html_on_directories(false)
            .not_found_service(spa_fallback);
        (
            api_router.merge(entry_routes).fallback_service(static_service),
            "static-dist",
        )
    } else {
        let shell_html = Arc::new(beeftv_web::render_shell_html(&workspace_id));
        let fallback_router = api_router.fallback(move || {
            let html = Arc::clone(&shell_html);
            async move { Html((*html).clone()) }
        });
        (fallback_router, "builtin-workbench")
    };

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

    axum::serve(listener, app)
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
    serve_spa_index(ctx, headers).await
}

async fn serve_spa_index(ctx: Arc<StaticWebContext>, headers: HeaderMap) -> Response {
    if ctx.require_auth
        && ctx.team_html.is_some()
        && !has_valid_team_session(&ctx.db, &headers).await
    {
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
    read_html_no_store(&ctx.index_html).await
}
