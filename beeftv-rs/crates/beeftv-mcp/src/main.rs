//! The remote branch never reads the workspace or desktop credentials.
use beeftv_db::{Database, DbConfig, repo};
use beeftv_mcp::{McpCli, remote::Remote, run_remote_loop, run_stdio_loop};
use beeftv_ops::WorkspaceOps;
use clap::Parser;
use std::{path::PathBuf, process::ExitCode};

async fn local(dir: PathBuf) -> Result<WorkspaceOps, ()> {
    let mut config = DbConfig::from_data_dir(dir);
    let file = config.db_path();
    if !file.is_file() {
        return Err(());
    }
    // Preserve WAL visibility. Immutable mode can omit committed WAL rows.
    let encoded = file
        .to_str()
        .ok_or(())?
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    config.dsn = Some(format!("sqlite:{encoded}?mode=ro"));
    let db = Database::open(&config).await.map_err(|_| ())?;
    let workspace = repo::ensure_default_workspace(db.pool()).await.map_err(|_| ())?;
    Ok(WorkspaceOps::new(db, workspace.id, None))
}

async fn run(cli: McpCli) -> Result<(), &'static str> {
    let io_error = "MCP stdio 连接已关闭";
    match (cli.data_dir, cli.api_base, cli.client_id) {
        (Some(dir), None, None) => {
            let ops = local(dir)
                .await
                .map_err(|_| "请指定已初始化且可只读访问的本地工作区")?;
            run_stdio_loop(ops).await.map_err(|_| io_error)
        }
        (None, Some(api), Some(id)) => {
            let token = std::env::var("BEEFTV_CLIENT_TOKEN").map_err(|_| "缺少 MCP 客户端环境凭据")?;
            let remote = Remote::new(&api, &id, token, cli.read_only, cli.all_business_tools)
                .map_err(|_| "请核对远程 API 地址、客户端 ID 和环境凭据")?;
            run_remote_loop(remote).await.map_err(|_| io_error)
        }
        _ => Err("请选择一个 MCP 连接模式"),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match McpCli::try_parse() {
        Ok(cli) => cli,
        Err(error) if !error.use_stderr() => {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(_) => {
            // Never repeat arbitrary arguments. A mistyped flag can contain a credential.
            eprintln!("启动参数无效，请使用 --help 查看本地与远程模式");
            return ExitCode::from(2);
        }
    };
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
