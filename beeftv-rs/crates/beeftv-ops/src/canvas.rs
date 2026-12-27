//! In-memory edits for a revision-checked operation. Persistence is owned by repo_operations.
use beeftv_db::DbError;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;
mod storyboard;

type Result<T> = std::result::Result<T, DbError>;
fn invalid(msg: &str) -> DbError {
    DbError::Invalid(msg.into())
}
pub fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}
fn id(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    let s = text(v, k);
    if s.is_empty() {
        return Err(invalid(&format!("缺少 {k}")));
    }
    Ok(s)
}
pub fn node<'a>(doc: &'a Value, id: &str) -> Result<&'a Value> {
    doc["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["id"] == id)
        .ok_or_else(|| DbError::NotFound(format!("节点不存在：{id}")))
}
fn mutable<'a>(doc: &'a mut Value, id: &str) -> Result<&'a mut Value> {
    doc["nodes"]
        .as_array_mut()
        .and_then(|list| list.iter_mut().find(|v| v["id"] == id))
        .ok_or_else(|| DbError::NotFound(format!("节点不存在：{id}")))
}
fn metadata(n: &mut Value) -> Result<&mut Value> {
    if n["metadata"].is_null() {
        n["metadata"] = json!({})
    }
    if !n["metadata"].is_object() {
        return Err(invalid("节点元数据无效"));
    }
    Ok(&mut n["metadata"])
}
fn array<'a>(doc: &'a mut Value, k: &str) -> Result<&'a mut Vec<Value>> {
    doc[k].as_array_mut().ok_or_else(|| invalid("节点或连线列表无效"))
}
fn draft(n: &mut Value, prompt: &str) -> Result<()> {
    let is_text = n["type"] == "text";
    let m = metadata(n)?;
    m["composerContent"] = json!(prompt);
    if is_text {
        m["content"] = json!(prompt)
    }
    if text(m, "storageKey").is_empty() && text(m, "taskId").is_empty() {
        m["prompt"] = json!(prompt)
    }
    Ok(())
}

fn append(doc: &mut Value, title: &str, kind: &str, prompt: &str) -> Result<Value> {
    if !matches!(kind, "image" | "video" | "audio" | "text" | "script") {
        return Err(invalid("不支持此节点类型"));
    }
    if title.trim().is_empty() || title.chars().count() > 100 {
        return Err(invalid("节点名称无效"));
    }
    let ident = id("node");
    let nodes = array(doc, "nodes")?;
    let (w, h) = if kind == "script" { (720, 540) } else { (360, 320) };
    let x = nodes
        .iter()
        .filter_map(|v| Some(v["position"]["x"].as_f64()? + v["width"].as_f64().unwrap_or(360.0) + 64.0))
        .fold(0.0, f64::max);
    let mut n = json!({"id":ident,"type":kind,"title":title,"position":{"x":x,"y":0},"width":w,"height":h,
        "metadata":{"nodeRole":"generator","status":"idle"}});
    draft(&mut n, prompt)?;
    if kind == "script" {
        n["metadata"]["storyboard"] = storyboard::empty();
    }
    nodes.push(n);
    Ok(json!({"id":ident,"type":kind,"title":title}))
}

fn configure(n: &mut Value, kind: &str, patch: &Value) -> Result<()> {
    if n["type"] != kind || !matches!(kind, "image" | "video" | "audio") {
        return Err(invalid("媒体节点类型不匹配"));
    }
    for (name, value) in patch.as_object().ok_or_else(|| invalid("节点配置无效"))? {
        match name.as_str() {
            "title" => continue,
            "prompt" => {
                draft(n, value.as_str().ok_or_else(|| invalid("提示词格式无效"))?)?;
                continue;
            }
            "model" => {
                if text(patch, name).is_empty() {
                    return Err(invalid("请选择模型"));
                }
            }
            "size" | "quality" if kind != "audio" => {}
            "count" if kind == "image" && value.as_u64().is_some_and(|n| n > 0) => {}
            "seconds"
                if kind == "video"
                    && text(patch, name)
                        .parse::<f64>()
                        .is_ok_and(|v| v.is_finite() && v > 0.0) => {}
            "generateAudio" | "vquality" | "videoEditOperation" | "watermark" if kind == "video" => {}
            "transparentBackground" if kind == "image" => {}
            "audioFormat" | "audioInstructions" | "audioSpeed" | "audioVolume" | "audioPitch"
            | "audioVoice"
                if kind == "audio" => {}
            _ => return Err(invalid(&format!("当前节点不支持参数 {name}"))),
        }
        if value.is_object() || value.is_array() {
            return Err(invalid("生成参数无效"));
        }
        metadata(n)?[name] = value.clone();
    }
    Ok(())
}

pub fn apply(op: &str, doc: &mut Value, p: &Value, manual: bool) -> Result<Value> {
    let target = text(p, "nodeId");
    match op {
        "canvas.create" => {
            Ok(json!({"title":doc["title"],"projectId":doc["projectId"],"folderId":doc["folderId"]}))
        }
        "canvas.document.commit" => {
            for (k, v) in p["document"]
                .as_object()
                .ok_or_else(|| invalid("请输入画布文档"))?
            {
                if !matches!(
                    k.as_str(),
                    "id" | "projectId"
                        | "workspaceProjectId"
                        | "createdAt"
                        | "updatedAt"
                        | "revision"
                        | "viewport"
                        | "remoteContentHash"
                ) {
                    doc[k] = v.clone();
                }
            }
            let mut seen = HashSet::new();
            for n in doc["nodes"].as_array().ok_or_else(|| invalid("画布节点无效"))? {
                if !seen.insert(field(n, "id")?) {
                    return Err(invalid("画布节点标识重复"));
                }
            }
            Ok(json!({"title":doc["title"]}))
        }
        "canvas.nodes.create" => {
            let nodes = p["nodes"]
                .as_array()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("请输入要创建的节点"))?;
            let mut created = Vec::new();
            for v in nodes {
                let item = append(doc, field(v, "title")?, field(v, "type")?, text(v, "prompt"))?;
                if let Some(data) = v.get("pluginData").filter(|v| v.is_object()) {
                    metadata(mutable(doc, text(&item, "id"))?)?["pluginData"] = data.clone();
                }
                created.push(item);
            }
            let ids: Vec<_> = created.iter().map(|v| text(v, "id")).collect();
            Ok(json!({"created":created,"createdNodes":created,"createdNodeIds":ids}))
        }
        "canvas.node.create" if manual => {
            let mut n = p["node"]
                .as_object()
                .cloned()
                .ok_or_else(|| invalid("节点无效"))?;
            if n.get("id").and_then(Value::as_str).is_none_or(str::is_empty) {
                n.insert("id".into(), json!(id("node")));
            }
            let nodes = array(doc, "nodes")?;
            if nodes.iter().any(|v| v["id"] == n["id"]) {
                return Err(DbError::Conflict("节点已存在".into()));
            }
            nodes.push(Value::Object(n.clone()));
            Ok(json!({"node":n}))
        }
        "canvas.node.move" | "canvas.node.update" | "canvas.node.configure" => {
            let n = mutable(doc, target)?;
            match op {
                "canvas.node.move" => n["position"] = p["position"].clone(),
                "canvas.node.configure" => configure(n, field(p, "kind")?, &p["patch"])?,
                _ => {
                    let patch = p["patch"]
                        .as_object()
                        .filter(|v| !v.is_empty())
                        .ok_or_else(|| invalid("补丁不能为空"))?;
                    if patch.contains_key("prompt")
                        && patch.contains_key("content")
                        && patch["prompt"] != patch["content"]
                    {
                        return Err(invalid("提示词与正文冲突"));
                    }
                    for (k, v) in patch {
                        match k.as_str() {
                            "title" if v.is_string() => n["title"] = v.clone(),
                            "prompt" | "content" => {
                                draft(n, v.as_str().ok_or_else(|| invalid("提示词无效"))?)?
                            }
                            "pluginData" if v.is_object() => {
                                let target = &mut metadata(n)?["pluginData"];
                                if !target.is_object() {
                                    *target = json!({})
                                }
                                target
                                    .as_object_mut()
                                    .unwrap()
                                    .extend(v.as_object().unwrap().clone());
                            }
                            "text" if manual => n["text"] = v.clone(),
                            _ => return Err(invalid("不支持此节点字段")),
                        }
                    }
                }
            }
            Ok(
                json!({"nodeId":target,"node":n,"draftConfigured":op=="canvas.node.configure","position":n["position"]}),
            )
        }
        "canvas.nodes.configure" => {
            let rev = doc["revision"].as_i64().unwrap_or(0) + 1;
            let mut seen = HashSet::new();
            let mut results = Vec::new();
            for patch in p["nodes"].as_array().ok_or_else(|| invalid("请输入节点配置"))? {
                let id = field(patch, "nodeId")?;
                if !seen.insert(id) {
                    return Err(invalid("不能在同一批次重复配置节点"));
                }
                let n = mutable(doc, id)?;
                configure(n, field(patch, "kind")?, &patch["patch"])?;
                results.push(json!({"nodeId":id,"node":n,"draftConfigured":true,"revision":rev,"canvasId":p["canvasId"]}));
            }
            Ok(json!({"nodes":results}))
        }
        "canvas.node.delete" => {
            node(doc, target)?;
            if doc["timeline"]["clips"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["nodeId"] == target)
            {
                return Err(DbError::Conflict("该节点仍在时间线中".into()));
            }
            array(doc, "nodes")?.retain(|v| v["id"] != target);
            let mut deleted = Vec::new();
            array(doc, "connections")?.retain(|edge| {
                if ["from", "to", "source", "target", "fromNodeId", "toNodeId"]
                    .iter()
                    .any(|k| edge[*k] == target)
                {
                    deleted.push(edge["id"].clone());
                    false
                } else {
                    true
                }
            });
            Ok(
                json!({"nodeId":target,"deleted":true,"deletedNodeIds":[target],"deletedEdgeIds":deleted}),
            )
        }
        "canvas.edge.create" => {
            let from = field(p, "fromNodeId")?;
            let to = field(p, "toNodeId")?;
            if from == to {
                return Err(invalid("不能连接同一节点"));
            }
            node(doc, from)?;
            node(doc, to)?;
            let edges = array(doc, "connections")?;
            if let Some(e) = edges
                .iter()
                .find(|v| v["fromNodeId"] == from && v["toNodeId"] == to)
            {
                return Ok(json!({"edgeId":e["id"],"created":false,"duplicate":true}));
            }
            let edge = id("edge");
            edges.push(json!({"id":edge,"fromNodeId":from,"toNodeId":to}));
            Ok(json!({"edgeId":edge,"created":true,"duplicate":false}))
        }
        "canvas.edge.delete" => {
            let id = field(p, "edgeId")?;
            let edges = array(doc, "connections")?;
            let initial = edges.len();
            edges.retain(|v| v["id"] != id);
            if initial == edges.len() {
                return Err(DbError::NotFound("连线不存在".into()));
            }
            Ok(json!({"edgeId":id,"deleted":true,"deletedEdgeIds":[id]}))
        }
        "canvas.node.bind_asset" => {
            let n = mutable(doc, target)?;
            let bind = &p["bound"];
            if n["type"] != bind["kind"] {
                return Err(invalid("节点和资源类型不匹配"));
            }
            let m = metadata(n)?;
            if !text(m, "taskId").is_empty() {
                return Err(DbError::Conflict("已有任务的节点不能替换为素材".into()));
            }
            for (k, v) in bind.as_object().ok_or_else(|| invalid("素材不可用"))? {
                if k != "kind" {
                    m[k] = v.clone()
                }
            }
            Ok(
                json!({"nodeId":target,"node":n,"referenceBound":true,"assetId":bind["assetId"],"resourceId":bind["resourceId"]}),
            )
        }
        "canvas.timeline.update" => {
            doc["timeline"] = p["resolvedTimeline"].clone();
            Ok(
                json!({"timelineUpdated":true,"timeline":doc["timeline"],"durationMs":doc["timeline"]["durationMs"],"refreshedNodeIds":p["refreshNodeIds"]}),
            )
        }
        _ if op.starts_with("canvas.script.") => storyboard::apply(op, doc, p),
        _ => Err(invalid("未知画布写入操作")),
    }
}
