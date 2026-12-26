//! BeefTV 桌面端嵌入式本地后端宿主机（Phase 5，1:1 替代原 Wails `backend/cmd/desktop`）。
//!
//! 职责：
//! - 绑定本地回环随机空闲端口 `127.0.0.1:0`（或通过 `--port` 指定端口），避免端口冲突
//! - 完整初始化本地 SQLite、资源存储、协议插件注册表、后台任务 Worker 与 Durable Agent 运行时
//! - 自动托管静态前端（`CANVAS_WEB_DIST_DIR/index.html`，默认 `../web/dist`），未构建时自动回退内置 `beeftv-web` 工作台
//! - 通过 stdout 输出单行 JSON 握手事件 `{ "event": "ready", "url": "...", "workspaceId": "...", "uiMode": "..." }`
//! - 可通过 `--open` 或 `BEEFTV_OPEN_BROWSER=1` 启动后自动打开系统默认浏览器

use anyhow::Result;
use axum::response::Html;
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    build_application,
    security::{RateLimiter, SecurityConfig},
    AppState,
};
use beeftv_db::{repo, Database, DbConfig};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use clap::Parser;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::services::{ServeDir, ServeFile};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "beeftv-desktop", about = "BeefTV embedded desktop host")]
struct DesktopCli {
    /// 本地数据目录
    #[arg(long, env = "CANVAS_BACKEND_DATA_DIR", default_value = "../.local/project-workbench-debug")]
    data_dir: PathBuf,

    /// 静态前端构建目录（存在 index.html 时优先托管，否则回退内置工作台 UI）
    #[arg(long, env = "CANVAS_WEB_DIST_DIR", default_value = "../web/dist")]
    web_dir: PathBuf,

    /// 监听端口（默认 0 表示自动分配空闲端口）
    #[arg(long, env = "CANVAS_DESKTOP_PORT", default_value_t = 0)]
    port: u16,

    /// 启动后自动在系统默认浏览器打开工作台
    #[arg(long, env = "BEEFTV_OPEN_BROWSER", default_value_t = false)]
    open: bool,
}

fn try_open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();

    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();

    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let cli = DesktopCli::parse();
    let db = Database::open(&DbConfig::from_data_dir(&cli.data_dir)).await?;
    db.ensure_core_tables().await?;
    beeftv_core::model_config::load(db.data_dir())?;
    let workspace = repo::ensure_default_workspace(db.pool()).await?;

    let plugin_registry = beeftv_api::load_plugin_registry(
        &db, &workspace.id, false, std::path::Path::new("../plugin-packages"),
    ).await?;
    let external_plugins = plugin_registry.list_manifests().iter().filter(|p| !p.builtin).count();

    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&cli.data_dir);
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        4,
    );
    let ops = WorkspaceOps::new(db.clone(), workspace.id.clone(), Some(worker.clone()));
    beeftv_ops::ensure_owner_token(db.data_dir())?;
    let mut agent = AgentRuntime::new(ops);
    agent.desktop = true;

    let workspace_id = workspace.id.clone();
    let api_router = build_application(AppState {
        db,
        workspace_id: workspace_id.clone(),
        text_replay,
        storage,
        plugin_registry,
        worker: worker.clone(),
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    }).await?;

    let index_html = cli.web_dir.join("index.html");
    let (app, ui_mode) = if index_html.is_file() {
        let static_service = ServeDir::new(&cli.web_dir)
            .append_index_html_on_directories(true)
            .not_found_service(ServeFile::new(index_html));
        (api_router.fallback_service(static_service), "static-dist")
    } else {
        let shell_html = Arc::new(beeftv_web::render_shell_html(&workspace_id));
        let fallback_router = api_router.fallback(move || {
            let html = Arc::clone(&shell_html);
            async move { Html((*html).clone()) }
        });
        (fallback_router, "builtin-workbench")
    };

    let bind_addr = format!("127.0.0.1:{}", cli.port);
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let url = format!("http://{local_addr}");

    tracing::info!(
        %url,
        workspace_id = %workspace_id,
        external_plugins,
        ui_mode,
        "beeftv-desktop embedded backend ready"
    );
    println!(
        "{}",
        json!({
            "event": "ready",
            "url": url,
            "workspaceId": workspace_id,
            "uiMode": ui_mode,
            "externalPlugins": external_plugins
        })
    );

    if cli.open {
        try_open_browser(&url);
    }

    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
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
    tracing::info!("shutdown signal received, stopping embedded task worker");
    worker.shutdown();
}
