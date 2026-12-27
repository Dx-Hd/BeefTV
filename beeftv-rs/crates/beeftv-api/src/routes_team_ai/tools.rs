//! 工具始终从已绑定的回合解析画布，模型参数中没有成员身份、凭据或计费选择。
use super::{
    ai, canvas,
    generation::{checked, digest, id, invalid, stale, strict, string},
    member,
    prompts::{asset, busy},
};
use crate::{ApiError, ApiResult, AppState, ok, routes_canvas_compat::notify_canvas_updated};
use ai::assistant::{self as db, Turn};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::{AppError, model_config};
use beeftv_db::models::TeamMemberRow;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;
type Result<T> = std::result::Result<T, ApiError>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    canvas_id: String,
}

fn denied() -> AppError {
    AppError::forbidden("此操作不属于当前画布或授权范围")
}
fn write(operation: &str) -> bool {
    matches!(
        operation,
        "canvas.nodes.create" | "canvas.node.update" | "canvas.node.delete" | "canvas.edge.create"
    )
}
pub(super) fn descriptors(edit: bool) -> Vec<Value> {
    let mut items = Vec::new();
    for (op, desc, keys) in [
        ("canvas.get", "读取当前团队画布", &["canvasId"][..]),
        ("asset.get", "读取画布或本轮指定的团队素材", &["assetId"]),
        (
            "canvas.node.update",
            "修改节点标题、提示词或文本",
            &["canvasId", "nodeId", "expectedRevision", "patch"],
        ),
        (
            "canvas.nodes.create",
            "向画布添加 1 至 8 个节点",
            &["canvasId", "nodes", "expectedRevision"],
        ),
        (
            "canvas.node.delete",
            "删除空闲节点和关联连线",
            &["canvasId", "nodeId", "expectedRevision"],
        ),
        (
            "canvas.edge.create",
            "连接两个节点",
            &["canvasId", "fromNodeId", "toNodeId", "expectedRevision"],
        ),
    ] {
        let read = !write(op);
        if !edit && !read {
            continue;
        }
        let mut properties = json!({});
        for key in keys {
            properties[*key] = match *key {
                "expectedRevision" => json!({"type":"integer","minimum":1}),
                "patch" => {
                    json!({"type":"object","properties":{"title":{"type":"string"},"prompt":{"type":"string"},"content":{"type":"string"}},"additionalProperties":false})
                }
                "nodes" => {
                    json!({"type":"array","minItems":1,"maxItems":8,"items":{"type":"object","required":["type","title"],"properties":{"type":{"enum":["image","video","text","audio","script"]},"title":{"type":"string"},"prompt":{"type":"string"}},"additionalProperties":false}})
                }
                _ => json!({"type":"string","minLength":1}),
            };
        }
        items.push(json!({"id":op,"summary":desc,"scope":"canvas","readOnly":read,"submitsGeneration":false,"replay":"safe",
            "assistantModes":if read{json!(["canvas","read-only"])}else{json!(["canvas"])},
            "params":{"type":"object","properties":properties,"required":keys,"additionalProperties":false}}));
    }
    items
}
pub(super) fn definitions(edit: bool) -> Vec<Value> {
    descriptors(edit).into_iter().map(|v|json!({"type":"function","function":{
        "name":string(&v["id"]).replace('.',"_"),"description":v["summary"],"parameters":v["params"]
    }})).collect()
}

async fn capabilities(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<Target>,
) -> ApiResult<Value> {
    let m = member(&s, &h, false, false).await?;
    canvas(&s, &m, &q.canvas_id).await?;
    let edit = m.role != "viewer";
    Ok(ok(
        json!({"canvasId":q.canvas_id,"permission":if edit{"edit"}else{"read"},"tools":descriptors(edit)}),
    ))
}
async fn begin(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &["canvasId", "permission"])?;
    let mode = id(&body["permission"], 4)?;
    if !matches!(mode, "edit" | "read") {
        return Err(invalid().into());
    }
    let m = member(&s, &h, mode == "edit", false).await?;
    let canvas_id = id(&body["canvasId"], 80)?;
    canvas(&s, &m, canvas_id).await?;
    Ok(ok(
        json!({"turnId":db::new_turn(s.db.pool(),&m,canvas_id,mode).await?}),
    ))
}
pub(super) async fn scope(
    s: &AppState,
    h: &HeaderMap,
    turn: &str,
    write: bool,
    open: bool,
) -> Result<(TeamMemberRow, Turn)> {
    let m = member(s, h, write, false).await?;
    let t = db::turn(s.db.pool(), &m, turn).await?;
    if open && t.read_only {
        return Err(db::legacy::read_only().into());
    }
    if open && t.state != "open" {
        return Err(denied().into());
    }
    Ok((m, t))
}

async fn info(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
) -> ApiResult<Value> {
    let (m, t) = scope(&s, &h, &turn, false, false).await?;
    let ops = if !t.read_only && t.state == "open" {
        descriptors(t.permission == "edit" && m.role != "viewer")
    } else {
        vec![]
    };
    Ok(ok(json!({"turn":t,"tools":ops})))
}

async fn bind(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &["sessionId"])?;
    let (m, t) = scope(&s, &h, &turn, false, true).await?;
    db::bind(s.db.pool(), &m, &t, id(&body["sessionId"], 128)?).await?;
    Ok(ok(json!({"bound":true})))
}
async fn end(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &[])?;
    let (m, t) = scope(&s, &h, &turn, false, false).await?;
    if t.read_only {
        return Err(db::legacy::read_only().into());
    }
    db::end(s.db.pool(), &m, &turn).await?;
    Ok(ok(json!({"closed":true})))
}

async fn receipt(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &["operationId"])?;
    let (m, t) = scope(&s, &h, &turn, false, false).await?;
    if t.read_only {
        let mut r =
            db::legacy::receipt(s.db.pool(), &m, &turn, id(&body["operationId"], 128)?).await?;
        sanitize(&mut r["result"]);
        return Ok(ok(r));
    }
    let r = ai::receipt(
        s.db.pool(),
        &m.team_id,
        &m.id,
        &turn,
        id(&body["operationId"], 128)?,
    )
    .await?
    .ok_or_else(|| AppError::not_found("未找到该操作回执"))?;
    Ok(ok(r))
}

pub(super) fn sanitize(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            obj.retain(|k, _| {
                let key = k.to_ascii_lowercase().replace(['_', '-'], "");
                !model_config::credential_key(&key)
                    && !key.contains("token")
                    && !key.contains("secret")
                    && !key.ends_with("url")
                    && !matches!(
                        key.as_str(),
                        "provider"
                            | "channelid"
                            | "accountid"
                            | "userid"
                            | "memberid"
                            | "teamid"
                            | "requestheaders"
                            | "credentials"
                            | "taskinput"
                            | "agentrequests"
                    )
            });
            obj.values_mut().for_each(sanitize);
        }
        Value::Array(items) => items.iter_mut().for_each(sanitize),
        Value::String(t)
            if t.contains("://") || t.starts_with("data:") || t.contains("Bearer ") =>
        {
            t.clear()
        }
        _ => {}
    }
}
fn contains_ref(val: &Value, key: &str) -> bool {
    match val {
        Value::Object(obj) => obj.iter().any(|(id, value)| {
            matches!(
                id.as_str(),
                "assetId" | "characterAssetId" | "teamGenerationAssetId"
            ) && value == key
                || contains_ref(value, key)
        }),
        Value::Array(items) => items.iter().any(|item| contains_ref(item, key)),
        _ => false,
    }
}

fn index(nodes: &[Value], key: &str) -> Result<usize> {
    let mut found = nodes.iter().enumerate().filter(|(_, v)| v["id"] == key);
    let i = found
        .next()
        .ok_or_else(|| AppError::not_found("目标节点不存在"))?
        .0;
    if found.next().is_some() {
        return Err(invalid().into());
    }
    Ok(i)
}
fn require_idle(node: &Value) -> Result<()> {
    if busy(&node["metadata"]) {
        return Err(AppError::conflict("生成中节点不能修改").into());
    }
    Ok(())
}
fn cycle(edges: &[Value], from: &str, to: &str) -> bool {
    let mut pending = vec![to];
    let mut seen = HashSet::new();
    while let Some(key) = pending.pop() {
        if key == from {
            return true;
        }
        if !seen.insert(key) {
            continue;
        }
        pending.extend(
            edges
                .iter()
                .filter(|edge| edge["fromNodeId"] == key)
                .map(|edge| string(&edge["toNodeId"])),
        );
    }
    false
}

fn edit_graph(doc: &mut Value, operation: &str, p: &Value) -> Result<Value> {
    let mut result =
        json!({"canvasId":p["canvasId"],"revision":checked(&p["expectedRevision"])?+1});
    let nodes = doc["nodes"].as_array_mut().ok_or_else(invalid)?;
    match operation {
        "canvas.node.update" => {
            strict(p, &["canvasId", "nodeId", "patch", "expectedRevision"])?;
            let target = id(&p["nodeId"], 80)?;
            let idx = index(nodes, target)?;
            let node = &mut nodes[idx];
            require_idle(node)?;
            let patch = &p["patch"];
            strict(patch, &["title", "prompt", "content"])?;
            for (field, v) in patch
                .as_object()
                .filter(|o| !o.is_empty())
                .ok_or_else(invalid)?
            {
                let text = v
                    .as_str()
                    .filter(|s| s.len() <= 256 * 1024)
                    .ok_or_else(invalid)?;
                if field == "title" {
                    if text.trim().is_empty() || text.len() > 512 {
                        return Err(invalid().into());
                    }
                    node["title"] = v.clone();
                } else {
                    if field == "content" && node["type"] != "text" {
                        return Err(denied().into());
                    }
                    if !node["metadata"].is_null() && !node["metadata"].is_object() {
                        return Err(invalid().into());
                    }
                    node["metadata"][field] = v.clone();
                    if field == "prompt" && !node["metadata"]["composerContent"].is_null() {
                        node["metadata"]["composerContent"] = v.clone();
                    }
                }
            }
            result["node"] = node.clone();
            result["nodeId"] = json!(target);
        }
        "canvas.nodes.create" => {
            strict(p, &["canvasId", "nodes", "expectedRevision"])?;
            let drafts = p["nodes"]
                .as_array()
                .filter(|v| (1..=8).contains(&v.len()))
                .ok_or_else(invalid)?;
            let mut created = vec![];
            for item in drafts {
                strict(item, &["title", "type", "prompt"])?;
                let kind = id(&item["type"], 32)?;
                if !matches!(kind, "text" | "image" | "video" | "audio" | "script")
                    || string(&item["prompt"]).len() > 256 * 1024
                    || (!item["prompt"].is_null() && !item["prompt"].is_string())
                {
                    return Err(invalid().into());
                }
                let title = id(&item["title"], 512)?;
                let entry = json!({"id":format!("node-{}",Uuid::new_v4()),"title":title,"type":kind,
                    "x":80+((nodes.len()%4)*400),"y":80+(nodes.len()/4)*340,"width":320,"height":240,
                    "metadata":{"prompt":string(&item["prompt"]),"status":"idle"}});
                nodes.push(entry.clone());
                created.push(entry);
            }
            result["created"] = json!(created);
        }
        "canvas.node.delete" => {
            strict(p, &["canvasId", "nodeId", "expectedRevision"])?;
            let target = id(&p["nodeId"], 80)?;
            let i = index(nodes, target)?;
            require_idle(&nodes[i])?;
            if nodes.iter().any(|node| node["parentId"] == target) {
                return Err(AppError::conflict("此节点仍有子节点").into());
            }
            nodes.remove(i);
            let mut removed = vec![];
            if let Some(edges) = doc["connections"].as_array_mut() {
                edges.retain(|edge| {
                    if edge["fromNodeId"] == target || edge["toNodeId"] == target {
                        removed.push(edge["id"].clone());
                        false
                    } else {
                        true
                    }
                });
            }
            result["deletedNodeIds"] = json!([target]);
            result["deletedEdgeIds"] = json!(removed);
        }
        "canvas.edge.create" => {
            strict(
                p,
                &["canvasId", "fromNodeId", "toNodeId", "expectedRevision"],
            )?;
            let from = id(&p["fromNodeId"], 80)?;
            let to = id(&p["toNodeId"], 80)?;
            for key in [from, to] {
                let node = &nodes[index(nodes, key)?];
                require_idle(node)?;
                if !matches!(
                    string(&node["type"]),
                    "image" | "drawing" | "audio" | "video" | "text" | "script" | "config"
                ) {
                    return Err(invalid().into());
                }
            }
            if doc["connections"].is_null() {
                doc["connections"] = json!([]);
            }
            let edges = doc["connections"].as_array_mut().ok_or_else(invalid)?;
            if cycle(edges, from, to)
                || edges
                    .iter()
                    .any(|edge| edge["fromNodeId"] == from && edge["toNodeId"] == to)
            {
                return Err(AppError::conflict("连线重复或将形成循环").into());
            }
            let edge_id = format!("edge-{}", Uuid::new_v4());
            edges.push(json!({"id":edge_id,"fromNodeId":from,"toNodeId":to}));
            result["edgeId"] = json!(edge_id);
            result["created"] = json!(true);
        }
        _ => return Err(denied().into()),
    }
    sanitize(&mut result);
    Ok(result)
}

pub(super) async fn execute(
    s: &AppState,
    h: &HeaderMap,
    turn: &str,
    op: &str,
    op_id: &str,
    params: &Value,
) -> Result<Value> {
    let (m, t) = scope(s, h, turn, write(op), true).await?;
    if !params.is_object() || params.to_string().len() > 1024 * 1024 {
        return Err(invalid().into());
    }
    if op != "asset.get" && params["canvasId"] != t.canvas_id {
        return Err(denied().into());
    }
    if write(op) {
        if t.permission != "edit" || !super::valid_id(op_id, 128) {
            return Err(denied().into());
        }
        let hash = digest(&json!([op, params]));
        if let Some(r) = ai::receipt(s.db.pool(), &m.team_id, &m.id, turn, op_id).await? {
            if r["payloadHash"] != hash {
                return Err(stale().into());
            }
            return Ok(r);
        }
        let (mut row, mut doc) = canvas(s, &m, &t.canvas_id).await?;
        if params["expectedRevision"] != row.revision {
            return Err(stale().into());
        }
        let result = edit_graph(&mut doc, op, params)?;
        doc.as_object_mut().ok_or_else(invalid)?.remove("revision");
        row.payload_json = doc.to_string();
        let receipt = ai::commit_edit(
            s.db.pool(),
            row.clone(),
            ai::Edit {
                member: &m.id,
                scope: turn,
                operation_id: op_id,
                operation: op,
                hash: &hash,
                result,
            },
        )
        .await?;
        if receipt["replayed"] == false {
            row.revision += 1;
            notify_canvas_updated(&row);
        }
        return Ok(receipt);
    }
    if !op_id.is_empty() {
        return Err(invalid().into());
    }
    let (row, mut doc) = canvas(s, &m, &t.canvas_id).await?;
    let mut result = match op {
        "canvas.get" => {
            strict(params, &["canvasId"])?;
            doc["id"] = json!(row.id);
            doc["title"] = json!(row.title);
            json!({"canvasId":t.canvas_id,"canvas":doc})
        }
        "asset.get" => {
            strict(params, &["assetId"])?;
            let key = id(&params["assetId"], 80)?;
            if !contains_ref(&doc["nodes"], key) {
                let calls = db::calls(s.db.pool(), &m, &t.canvas_id, Some(turn), None).await?;
                let permit = calls
                    .iter()
                    .filter(|c| !c.request_id.is_empty())
                    .filter_map(|c| c.input().ok())
                    .any(|body| {
                        body["references"].as_array().is_some_and(|refs| {
                            refs.iter().any(|v| v["kind"] == "asset" && v["id"] == key)
                        }) || body["attachments"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|v| v["assetId"] == key))
                    });
                if !permit {
                    return Err(denied().into());
                }
            }
            json!({"assetId":key,"asset":asset(s,&m.team_id,key).await?})
        }
        _ => return Err(denied().into()),
    };
    sanitize(&mut result);
    Ok(json!({"result":result,"replayed":false}))
}

async fn tools(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &["operation", "operationId", "params"])?;
    let result = execute(
        &s,
        &h,
        &turn,
        id(&body["operation"], 64)?,
        body["operationId"].as_str().unwrap_or(""),
        &body["params"],
    )
    .await?;
    Ok(ok(result))
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/capabilities", get(capabilities))
        .route("/turns", post(begin))
        .route("/turns/{turn}", get(info))
        .route("/turns/{turn}/session", post(bind))
        .route("/turns/{turn}/end", post(end))
        .route("/turns/{turn}/tools", post(tools))
        .route("/turns/{turn}/receipt", post(receipt))
}
