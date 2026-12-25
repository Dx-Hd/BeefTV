//! 本机 MCP（Model Context Protocol）JSON-RPC 2.0 Stdio 服务器与 CLI 契约
//! （1:1 替代原 `backend/cmd/beeftv`）。

use beeftv_core::AppError;
use beeftv_ops::WorkspaceOps;
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Parser)]
#[command(name = "beeftv-mcp", about = "BeefTV local MCP stdio server")]
pub struct McpCli {
    #[arg(long, env = "CANVAS_BACKEND_DATA_DIR", default_value = "../.local/project-workbench-debug")]
    pub data_dir: PathBuf,
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[serde(default)]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

impl JsonRpcResponse {
    fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

pub fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "list_projects",
                "description": "列出当前工作区下的短剧/创作项目",
                "inputSchema": {
                    "type": "object",
                    "properties": { "limit": { "type": "integer", "default": 50 } }
                }
            },
            {
                "name": "list_canvases",
                "description": "列出当前工作区下的画布工程",
                "inputSchema": {
                    "type": "object",
                    "properties": { "limit": { "type": "integer", "default": 50 } }
                }
            },
            {
                "name": "get_canvas_summary",
                "description": "读取指定画布的节点摘要视图（只读）",
                "inputSchema": {
                    "type": "object",
                    "required": ["canvasId"],
                    "properties": { "canvasId": { "type": "string" } }
                }
            },
            {
                "name": "list_workflows",
                "description": "列出可复用的画布工作流模板",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "list_skills",
                "description": "列出本地已安装的创作技能",
                "inputSchema": { "type": "object", "properties": {} }
            }
        ]
    })
}

/// 分发单条 MCP JSON-RPC 2.0 请求。
pub async fn handle_rpc(ops: &WorkspaceOps, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
    let id = req.id?;

    match req.method.as_str() {
        "initialize" => Some(JsonRpcResponse::ok(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "serverInfo": { "name": "beeftv-mcp", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "tools": {} }
            }),
        )),
        "ping" => Some(JsonRpcResponse::ok(id, json!({}))),
        "tools/list" => Some(JsonRpcResponse::ok(id, tool_definitions())),
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            match dispatch_tool(ops, name, &args).await {
                Ok(data) => Some(JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&data).unwrap_or_default()
                        }]
                    }),
                )),
                Err(err) => Some(JsonRpcResponse::err(id, -32000, err.public_message())),
            }
        }
        other => Some(JsonRpcResponse::err(
            id,
            -32601,
            format!("method not found: {other}"),
        )),
    }
}

async fn dispatch_tool(ops: &WorkspaceOps, name: &str, args: &Value) -> Result<Value, AppError> {
    match name {
        "list_projects" => {
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
            let items = ops.list_projects(limit).await?;
            serde_json::to_value(items).map_err(AppError::internal)
        }
        "list_canvases" => {
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
            let items = ops.list_canvases(limit).await?;
            serde_json::to_value(items).map_err(AppError::internal)
        }
        "get_canvas_summary" => {
            let canvas_id = args
                .get("canvasId")
                .and_then(|v| v.as_str())
                .ok_or_else(|| AppError::bad_request("缺少参数 canvasId"))?;
            let summary = ops.get_canvas_summary(canvas_id).await?;
            serde_json::to_value(summary).map_err(AppError::internal)
        }
        "list_workflows" => ops.list_workflows(50).await,
        "list_skills" => {
            let skills = ops.list_skills().await?;
            serde_json::to_value(skills).map_err(AppError::internal)
        }
        unknown => Err(AppError::not_found(format!("未知 MCP 工具: {unknown}"))),
    }
}

/// 以 Stdio 逐行 JSON-RPC 模式运行 MCP 服务循环。
pub async fn run_stdio_loop(ops: WorkspaceOps) -> std::io::Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin).lines();

    while let Some(line) = reader.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Result<JsonRpcRequest, _> = serde_json::from_str(trimmed);
        let resp = match parsed {
            Ok(req) => handle_rpc(&ops, req).await,
            Err(e) => {
                tracing::warn!(%e, "invalid json-rpc request line");
                Some(JsonRpcResponse::err(Value::Null, -32700, "Parse error"))
            }
        };
        if let Some(reply) = resp {
            let mut out = serde_json::to_string(&reply).unwrap_or_default();
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_core_mcp_tools() {
        let defs = tool_definitions();
        let arr = defs["tools"].as_array().unwrap();
        assert!(arr.len() >= 5);
        assert!(arr.iter().any(|t| t["name"] == "get_canvas_summary"));
    }
}
