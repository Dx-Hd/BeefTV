//! JSON-RPC stdio with separate, explicit local and authenticated HTTP modes.
mod protocol;
pub mod remote;

use beeftv_core::AppError;
use beeftv_ops::WorkspaceOps;
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "beeftv-mcp", about = "BeefTV MCP 标准输入输出服务")]
pub struct McpCli {
    /// 以只读方式打开已有的本地工作区
    #[arg(long, required_unless_present = "api_base", conflicts_with = "api_base")]
    pub data_dir: Option<PathBuf>,
    /// 以 /api 结尾的可信 HTTPS 服务地址。本机回环可用 HTTP
    #[arg(long, requires = "client_id")]
    pub api_base: Option<String>,
    /// 已登记的外部客户端 ID，令牌仅从环境变量 BEEFTV_CLIENT_TOKEN 读取
    #[arg(long, requires = "api_base")]
    pub client_id: Option<String>,
    /// 进一步限制为只读工具
    #[arg(long)]
    pub read_only: bool,
    /// 将每个已授权业务接口单独注册为工具，默认使用 business.list 和 business.call
    #[arg(long, requires = "api_base")]
    pub all_business_tools: bool,
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[serde(default)]
    pub jsonrpc: String,
    #[serde(default, deserialize_with = "rpc_id")]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

fn rpc_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(de).map(Some)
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

pub async fn handle_rpc(ops: &WorkspaceOps, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
    protocol::Server::Local(ops).handle(req).await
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

pub async fn run_stdio_loop(ops: WorkspaceOps) -> std::io::Result<()> {
    protocol::Server::Local(&ops).stdio().await
}

pub async fn run_remote_loop(remote: remote::Remote) -> std::io::Result<()> {
    protocol::Server::Remote(&remote).stdio().await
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
