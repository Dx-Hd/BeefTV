use crate::{JsonRpcRequest, JsonRpcResponse as Reply, dispatch_tool, remote::Remote, tool_definitions};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::client::validate_json_keys;
use serde_json::{Value, json};
use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

// Bounded base64 frame for a 64 MiB upload, with room for its JSON metadata.
const MAX_FRAME: usize = 92 << 20;

pub(super) enum Server<'a> {
    Local(&'a WorkspaceOps),
    Remote(&'a Remote),
}

impl Server<'_> {
    pub async fn handle(&self, req: JsonRpcRequest) -> Option<Reply> {
        if req.jsonrpc != "2.0"
            || req.method.is_empty()
            || req
                .id
                .as_ref()
                .is_some_and(|v| !(v.is_string() || v.is_i64() || v.is_u64()))
        {
            return Some(Reply::err(Value::Null, -32600, "Invalid Request"));
        }
        // Notifications, including spoofed notifications named tools/call, cannot write.
        let id = req.id?;
        if !req.params.is_null() && !req.params.is_object() {
            return Some(Reply::err(id, -32602, "Invalid params"));
        }
        Some(match req.method.as_str() {
            "initialize" => {
                let protocol = req.params["protocolVersion"]
                    .as_str()
                    .filter(|s| matches!(*s, "2025-03-26" | "2025-06-18" | "2025-11-25"))
                    .unwrap_or("2024-11-05");
                Reply::ok(
                    id,
                    json!({"protocolVersion":protocol,
                    "serverInfo":{"name":"beeftv-mcp","version":env!("CARGO_PKG_VERSION")},
                    "capabilities":{"tools":{}}}),
                )
            }
            "ping" => Reply::ok(id, json!({})),
            "tools/list" => match self {
                Server::Local(_) => Reply::ok(id, tool_definitions()),
                Server::Remote(remote) => match remote.tools().await {
                    Ok(list) => Reply::ok(id, list),
                    Err(e) => Reply::err(id, -32000, e.json().to_string()),
                },
            },
            "tools/call" => {
                let mut params = req.params;
                let args = params
                    .get_mut("arguments")
                    .map(Value::take)
                    .unwrap_or_else(|| json!({}));
                let Some(name) = params["name"]
                    .as_str()
                    .filter(|s| !s.is_empty() && args.is_object())
                else {
                    return Some(Reply::err(id, -32602, "Invalid tool arguments"));
                };
                match self {
                    Server::Remote(remote) => {
                        let content=remote.call(name,args).await.unwrap_or_else(|e|
                            json!({"isError":true,"content":[{"type":"text","text":e.json().to_string()}]}));
                        Reply::ok(id, content)
                    }
                    Server::Local(ops) => match dispatch_tool(ops, name, &args).await {
                        Ok(mut data) => {
                            crate::remote::redact(&mut data, "");
                            Reply::ok(id, json!({"content":[{"type":"text","text":data.to_string()}]}))
                        }
                        Err(_) => Reply::err(id, -32000, "只读工具不可用或参数无效"),
                    },
                }
            }
            _ => Reply::err(id, -32601, "Method not found"),
        })
    }

    async fn frame(&self, raw: &[u8]) -> Option<Reply> {
        if raw.len() > MAX_FRAME {
            return Some(Reply::err(Value::Null, -32600, "Frame too large"));
        }
        if raw.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        if !validate_json_keys(raw) {
            return Some(Reply::err(Value::Null, -32700, "Parse error"));
        }
        let Ok(req) = serde_json::from_slice(raw) else {
            return Some(Reply::err(Value::Null, -32600, "Invalid Request"));
        };
        self.handle(req).await
    }

    pub async fn stdio(&self) -> io::Result<()> {
        let mut stdin = BufReader::new(io::stdin());
        let mut stdout = io::stdout();
        while let Some(line) = read_frame(&mut stdin).await? {
            if let Some(reply) = self.frame(&line).await {
                let mut bytes = serde_json::to_vec(&reply)?;
                bytes.push(b'\n');
                stdout.write_all(&bytes).await?;
                stdout.flush().await?;
            }
        }
        Ok(())
    }
}

async fn read_frame<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        let end = buf.iter().position(|b| *b == b'\n');
        let count = end.unwrap_or(buf.len());
        let keep = count.min((MAX_FRAME + 1).saturating_sub(line.len()));
        line.extend_from_slice(&buf[..keep]);
        r.consume(count + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(line));
        }
    }
}
