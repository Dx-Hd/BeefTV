//! 本机 MCP（Model Context Protocol）独立 Stdio 可执行入口。
//!
//! 启动方式：`cargo run -p beeftv-mcp -- --data-dir "../.local/project-workbench-debug"`
//! 所有日志输出到 stderr，stdout 严格保留给 JSON-RPC 2.0 协议帧。

use anyhow::Result;
use beeftv_db::{repo, Database, DbConfig};
use beeftv_mcp::{run_stdio_loop, McpCli};
use beeftv_ops::WorkspaceOps;
use clap::Parser;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .init();

    let cli = McpCli::parse();
    let db = Database::open(&DbConfig::from_data_dir(&cli.data_dir)).await?;
    db.ensure_core_tables().await?;
    let workspace = repo::ensure_default_workspace(db.pool()).await?;

    let ops = WorkspaceOps::new(db, workspace.id, None);
    run_stdio_loop(ops).await?;
    Ok(())
}
