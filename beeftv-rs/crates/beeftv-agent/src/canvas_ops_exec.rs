//! Agent 富上下文构造（真实节点详情 + 已启用技能）与受控画布分镜建节点执行器。

use beeftv_db::repo;
use beeftv_ops::{CanvasSummaryView, WorkspaceOps};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use uuid::Uuid;

const MAX_SELECTED_DETAIL: usize = 800;
const MAX_SKILL_TEMPLATE: usize = 1600;
const OPS_FENCE_OPEN: &str = "```beeftv-canvas-ops";

fn clip_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn extract_skill_ids(skills: &[Value]) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for item in skills {
        let raw = item
            .get("skillId")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(id) = raw
            && seen.insert(id.to_string())
        {
            ids.push(id.to_string());
        }
    }
    ids
}

pub async fn build_rich_system_prompt(
    ops: &WorkspaceOps,
    canvas_ctx: Option<&CanvasSummaryView>,
    raw_canvas_doc: Option<&Value>,
    selected_node_ids: &[String],
    skills: &[Value],
    permission_mode: Option<&str>,
) -> String {
    let mut sys = String::from(
        "你是 BeefTV 影视与短剧创作助手，擅长分镜拆解、剧本润色、画面提示词与画布创作指导。请用简洁清晰的中文回答。",
    );

    if let Some(c) = canvas_ctx {
        sys.push_str(&format!(
            "\n\n当前画布：「{}」(revision={}, 共 {} 个节点)",
            c.title, c.revision, c.node_count
        ));
        if !c.nodes.is_empty() {
            sys.push_str("\n节点概览：");
            for node in c.nodes.iter().take(30) {
                let label = if node.label.trim().is_empty() {
                    "(未命名)"
                } else {
                    node.label.trim()
                };
                let mut extras = Vec::new();
                if !node.model.is_empty() {
                    extras.push(format!("model={}", node.model));
                }
                if !node.size.is_empty() {
                    extras.push(format!("size={}", node.size));
                }
                let extra_str = if extras.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", extras.join(", "))
                };
                let prompt_str = if !node.prompt.is_empty() {
                    format!(" | 提示词: {}", clip_chars(&node.prompt, 80))
                } else {
                    String::new()
                };
                sys.push_str(&format!(
                    "\n- [{}] ({}) {}{}{}",
                    node.id, node.node_type, label, extra_str, prompt_str
                ));
            }
            if c.nodes.len() > 30 {
                sys.push_str(&format!("\n- ... 其余 {} 个节点省略", c.nodes.len() - 30));
            }
        }
    }

    if !selected_node_ids.is_empty() {
        let selected_set: HashSet<&str> = selected_node_ids.iter().map(String::as_str).collect();
        if let Some(nodes) = raw_canvas_doc
            .and_then(|d| d.get("nodes"))
            .and_then(Value::as_array)
        {
            let matched: Vec<&Value> = nodes
                .iter()
                .filter(|n| {
                    n.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| selected_set.contains(id))
                })
                .collect();
            if !matched.is_empty() {
                sys.push_str("\n\n当前选中节点详情：");
                for n in matched.iter().take(12) {
                    let id = n.get("id").and_then(Value::as_str).unwrap_or("");
                    let ntype = n.get("type").and_then(Value::as_str).unwrap_or("unknown");
                    let title = n.get("title").and_then(Value::as_str).unwrap_or("(未命名)");
                    let meta = n.get("metadata");
                    sys.push_str(&format!("\n- 节点 {id} ({ntype}) 标题「{title}」"));
                    if let Some(m) = meta {
                        if let Some(model) = m.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            sys.push_str(&format!(" model={model}"));
                        }
                        if let Some(size) = m.get("size").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            sys.push_str(&format!(" size={size}"));
                        }
                        if let Some(prompt) = m.get("prompt").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            sys.push_str(&format!("\n  提示词：{}", clip_chars(prompt, MAX_SELECTED_DETAIL)));
                        }
                        if matches!(ntype, "text" | "script" | "markdown")
                            && let Some(content) = m.get("content").and_then(Value::as_str).filter(|s| !s.trim().is_empty() && !s.trim_start().starts_with("data:"))
                        {
                            sys.push_str(&format!("\n  正文：{}", clip_chars(content, MAX_SELECTED_DETAIL)));
                        }
                    }
                }
            }
        } else {
            sys.push_str(&format!("\n当前选中节点 ID：{}", selected_node_ids.join(", ")));
        }
    }

    let skill_ids = extract_skill_ids(skills);
    if !skill_ids.is_empty()
        && let Ok(all_skills) = repo::list_skills(ops.db().pool(), ops.workspace_id()).await
    {
        let mut injected = Vec::new();
        for sid in skill_ids.iter().take(6) {
            if let Some(skill) = all_skills.iter().find(|s| s.id == *sid) {
                let mut block = format!("### 技能：{}", skill.name);
                if !skill.description.trim().is_empty() {
                    block.push_str(&format!("\n说明：{}", clip_chars(&skill.description, 240)));
                }
                if !skill.instruction.trim().is_empty() {
                    block.push_str(&format!(
                        "\n规范：\n{}",
                        clip_chars(&skill.instruction, MAX_SKILL_TEMPLATE)
                    ));
                }
                injected.push(block);
            }
        }
        if !injected.is_empty() {
            sys.push_str("\n\n已启用技能规范：\n");
            sys.push_str(&injected.join("\n\n"));
        }
    }

    if permission_mode != Some("read-only") {
        sys.push_str(
            "\n\n仅当用户明确要求在画布上新建分镜、镜头、文本、图片或视频节点时，可在回复末尾附带一个 fenced 代码块：\n\
             ```beeftv-canvas-ops\n\
             {\"createNodes\":[{\"type\":\"text|image|video\",\"title\":\"镜头标题\",\"prompt\":\"提示词\",\"content\":\"正文(仅text)\",\"size\":\"9:16\"}],\"connectSequentially\":true}\n\
             ```\n\
             普通问答请不要输出该代码块。",
        );
    }

    sys
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CanvasOpsSpec {
    #[serde(default)]
    create_nodes: Vec<CreateNodeSpec>,
    #[serde(default = "default_true")]
    connect_sequentially: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateNodeSpec {
    #[serde(rename = "type", default)]
    node_type: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    size: String,
}

fn node_geometry(node_type: &str, size: &str) -> (f64, f64) {
    if node_type == "text" {
        return (320.0, 220.0);
    }
    match size.trim() {
        "9:16" | "2:3" | "3:4" => (270.0, 480.0),
        "16:9" | "3:2" | "4:3" => (480.0, 270.0),
        _ => (320.0, 320.0),
    }
}

fn parse_ops_block(reply_text: &str) -> Option<(String, CanvasOpsSpec)> {
    let start = reply_text.find(OPS_FENCE_OPEN)?;
    let after_open = &reply_text[start + OPS_FENCE_OPEN.len()..];
    let body_start = after_open.find('\n').map(|i| i + 1)?;
    let body_rest = &after_open[body_start..];
    let close_rel = body_rest.find("```")?;
    let json_str = body_rest[..close_rel].trim();
    let spec: CanvasOpsSpec = serde_json::from_str(json_str).ok()?;
    let end = start + OPS_FENCE_OPEN.len() + body_start + close_rel + 3;
    let cleaned = format!("{}{}", reply_text[..start].trim_end(), reply_text[end..].trim_start())
        .trim()
        .to_string();
    Some((cleaned, spec))
}

pub async fn extract_and_apply_canvas_ops(
    ops: &WorkspaceOps,
    canvas_id: &str,
    permission_mode: Option<&str>,
    reply_text: String,
) -> (String, Option<Value>) {
    if permission_mode == Some("read-only") || canvas_id.trim().is_empty() {
        return (reply_text, None);
    }
    let Some((cleaned, spec)) = parse_ops_block(&reply_text) else {
        return (reply_text, None);
    };
    if spec.create_nodes.is_empty() {
        return (cleaned, None);
    }

    let Ok(existing) = ops.get_canvas_raw_json(canvas_id).await else {
        return (cleaned, None);
    };
    let mut doc: Value = serde_json::from_str(&existing.payload_json)
        .unwrap_or_else(|_| json!({ "nodes": [], "connections": [] }));
    if !doc.is_object() {
        doc = json!({ "nodes": [], "connections": [] });
    }
    let doc_obj = doc.as_object_mut().expect("doc is object");

    let (mut origin_x, origin_y) = {
        let mut max_right = 80.0_f64;
        let mut min_y = 120.0_f64;
        let mut saw = false;
        if let Some(arr) = doc_obj.get("nodes").and_then(Value::as_array) {
            for n in arr {
                let x = n.get("position").and_then(|p| p.get("x")).and_then(Value::as_f64).unwrap_or(0.0);
                let y = n.get("position").and_then(|p| p.get("y")).and_then(Value::as_f64).unwrap_or(0.0);
                let w = n.get("width").and_then(Value::as_f64).unwrap_or(320.0);
                if x + w > max_right {
                    max_right = x + w;
                }
                if !saw || y < min_y {
                    min_y = y;
                    saw = true;
                }
            }
        }
        if saw { (max_right + 120.0, min_y) } else { (120.0, 120.0) }
    };
    let row_start_x = origin_x;
    let mut row_y = origin_y;
    let mut row_max_h = 0.0_f64;

    let mut created_node_ids = Vec::new();
    let mut created_edge_ids = Vec::new();
    let mut new_nodes = Vec::new();

    for (idx, item) in spec.create_nodes.iter().take(24).enumerate() {
        let ntype = match item.node_type.trim().to_ascii_lowercase().as_str() {
            "image" => "image",
            "video" => "video",
            "audio" => "audio",
            _ => "text",
        };
        let (w, h) = node_geometry(ntype, &item.size);
        if idx > 0 && idx % 4 == 0 {
            origin_x = row_start_x;
            row_y += row_max_h + 80.0;
            row_max_h = 0.0;
        }
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let id = format!("agent-{ntype}-{short}");
        let mut meta = Map::new();
        if !item.prompt.trim().is_empty() {
            meta.insert("prompt".to_string(), json!(item.prompt.trim()));
        }
        if ntype == "text" && !item.content.trim().is_empty() {
            meta.insert("content".to_string(), json!(item.content.trim()));
        }
        if !item.size.trim().is_empty() {
            meta.insert("size".to_string(), json!(item.size.trim()));
        }
        let title = if item.title.trim().is_empty() {
            format!("分镜 {}", idx + 1)
        } else {
            item.title.trim().to_string()
        };
        new_nodes.push(json!({
            "id": id,
            "type": ntype,
            "title": title,
            "position": { "x": origin_x, "y": row_y },
            "width": w,
            "height": h,
            "metadata": meta,
        }));
        created_node_ids.push(id);
        origin_x += w + 96.0;
        if h > row_max_h {
            row_max_h = h;
        }
    }

    let nodes_arr = doc_obj
        .entry("nodes".to_string())
        .or_insert_with(|| json!([]));
    if let Value::Array(arr) = nodes_arr {
        arr.extend(new_nodes);
    }

    if spec.connect_sequentially && created_node_ids.len() > 1 {
        let conns_arr = doc_obj
            .entry("connections".to_string())
            .or_insert_with(|| json!([]));
        if let Value::Array(arr) = conns_arr {
            for pair in created_node_ids.windows(2) {
                let edge_id = format!("agent-edge-{}", &Uuid::new_v4().simple().to_string()[..8]);
                arr.push(json!({
                    "id": edge_id,
                    "fromNodeId": pair[0],
                    "toNodeId": pair[1],
                }));
                created_edge_ids.push(edge_id);
            }
        }
    }

    let payload_json = match serde_json::to_string(&doc) {
        Ok(s) => s,
        Err(_) => return (cleaned, None),
    };
    let saved = match repo::update_canvas_project(
        ops.db().pool(),
        ops.workspace_id(),
        canvas_id,
        None,
        Some(payload_json),
        Some(existing.revision),
    )
    .await
    {
        Ok(Some(row)) => row,
        _ => return (cleaned, None),
    };

    let _ = repo::create_canvas_snapshot(
        ops.db().pool(),
        ops.workspace_id(),
        &saved.id,
        saved.revision,
        saved.title.clone(),
        saved.payload_json.clone(),
        "agent",
    )
    .await;

    let change = json!({
        "canvasId": saved.id,
        "revision": saved.revision,
        "createdNodeIds": created_node_ids,
        "createdEdgeIds": created_edge_ids,
    });
    (cleaned, Some(change))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_strips_canvas_ops_block() {
        let raw = "已为你设计 2 个镜头：\n```beeftv-canvas-ops\n{\"createNodes\":[{\"type\":\"text\",\"title\":\"镜头1\",\"content\":\"雨夜街头\"},{\"type\":\"video\",\"title\":\"镜头2\",\"prompt\":\"缓推\",\"size\":\"9:16\"}],\"connectSequentially\":true}\n```";
        let (cleaned, spec) = parse_ops_block(raw).unwrap();
        assert_eq!(cleaned, "已为你设计 2 个镜头：");
        assert_eq!(spec.create_nodes.len(), 2);
        assert!(spec.connect_sequentially);
    }
}
