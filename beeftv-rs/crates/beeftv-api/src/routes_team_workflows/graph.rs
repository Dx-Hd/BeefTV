//! 绑定模板定义与当前画布的工作流容器、槽位、连线及可见文本输入。
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Step {
    pub node: String,
    pub slot: String,
    pub title: String,
    pub metadata: Value,
    pub parents: Vec<usize>,
}

fn invalid() -> AppError {
    AppError::bad_request("工作流模板与画布实例不一致，请重新添加工作流")
}
fn array<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>, AppError> {
    v[k].as_array().ok_or_else(invalid)
}

pub(super) fn empty_slot(metadata: &Value) -> bool {
    metadata.as_object().is_some_and(|m| {
        m.keys().all(|key| {
            matches!(
                key.as_str(),
                "workflowSlot"
                    | "nodeRole"
                    | "status"
                    | "model"
                    | "prompt"
                    | "composerContent"
                    | "size"
                    | "quality"
                    | "count"
            )
        })
    }) && metadata["status"] != "loading"
}

fn prompt(config: &Value, bound: Option<(&str, &str)>) -> Result<String, AppError> {
    let template = string(&config["prompt"]);
    let text = if let Some((input, value)) = bound {
        let token = format!("@[node:{input}]");
        if template.contains(&token) {
            template.replace(&token, value)
        } else {
            value.to_owned()
        }
    } else {
        template.to_owned()
    };
    if text.trim().is_empty()
        || text.len() > 1 << 20
        || ["@[node:", "@[skill:", "@技能"]
            .iter()
            .any(|part| text.contains(part))
        || ["@角色", "@图片", "@视频", "@音频"].iter().any(|part| {
            text.split(part)
                .skip(1)
                .any(|s| s.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        })
    {
        return Err(AppError::bad_request(
            "请提供有效的工作流提示词，动态素材引用须通过模板连线传入",
        ));
    }
    Ok(text)
}

pub(super) fn compile(
    document: &mut Value,
    definition: &Value,
    instance: &str,
    template: &str,
    revision: i64,
    first: bool,
) -> Result<Vec<Step>, AppError> {
    let nodes = array(document, "nodes")?;
    let mut canvas = HashMap::new();
    let mut slots = HashMap::new();
    for item in nodes {
        let id = identifier(&item["id"], 80)?;
        if canvas.insert(id, item).is_some() {
            return Err(invalid());
        }
        let slot = &item["metadata"]["workflowSlot"];
        if slot["instanceId"] == instance
            && slots.insert(identifier(&slot["nodeId"], 128)?, item).is_some()
        {
            return Err(invalid());
        }
    }
    let control = canvas.get(instance).ok_or_else(invalid)?;
    let parent = identifier(&control["parentId"], 80)?;
    let saved = &control["metadata"]["reusableWorkflow"];
    if control["type"] != "workflow-control"
        || canvas
            .get(parent)
            .is_none_or(|v| v["type"] != "reusable-workflow")
        || saved["templateId"] != template
        || saved["templateRevision"] != revision
        || !crate::routes_canvas_workflows::definition::same_team_graph(
            &saved["definition"],
            definition,
        )
        || definition["version"] != 1
        || slots.len() != array(definition, "nodes")?.len()
    {
        return Err(invalid());
    }
    let mut text = None;
    let mut slot_ids = HashMap::new();
    for node in array(definition, "nodes")? {
        let id = identifier(&node["id"], 128)?;
        let slot = slots.get(id).ok_or_else(invalid)?;
        let meta = &slot["metadata"];
        let binding = &meta["workflowSlot"];
        if slot_ids.insert(id, string(&slot["id"])).is_some()
            || slot["parentId"] != parent
            || binding["role"] != node["role"]
            || binding["mediaType"] != node["mediaType"]
            || slot["type"] != node["mediaType"]
            || node["useDefault"] == true
            || ["text", "resourceId", "sourceTaskId", "videoDurationSourceNodeId"]
                .iter()
                .any(|key| !string(&node[*key]).is_empty())
        {
            return Err(invalid());
        }
        if node["role"] == "input" && node["mediaType"] == "text" {
            let value = string(&meta["content"]);
            if text.is_some()
                || value.trim().is_empty()
                || value.len() > 1 << 20
                || !string(&node["operationId"]).is_empty()
                || node["config"].as_object().is_some_and(|m| !m.is_empty())
            {
                return Err(AppError::bad_request("请检查团队工作流的单个文本输入槽及内容"));
            }
            text = Some((id, value));
        } else if node["role"] != "operation"
            || node["mediaType"] != "image"
            || node["operationId"] != "generate.image"
            || node["operationVersion"] != 1
        {
            return Err(AppError::bad_request(
                "团队运行仅支持文本输入、图片生成步骤和图片参考连线",
            ));
        } else if first && !empty_slot(meta) {
            return Err(AppError::conflict("图片槽位已有内容，不能覆盖"));
        }
    }
    let order = crate::workflow_executor::topo_order(definition).map_err(AppError::bad_request)?;
    if order.is_empty() || order.len() > 256 {
        return Err(invalid());
    }
    let mut edges = array(definition, "edges")?.iter().collect::<Vec<_>>();
    edges.sort_by_key(|edge| edge["order"].as_i64().unwrap_or(0));
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut target = None;
    let text_id = text.map(|t| t.0);
    for edge in edges {
        let from = string(&edge["fromNodeId"]);
        let to = string(&edge["toNodeId"]);
        if edge["fromPort"] != "output"
            || !slots.contains_key(from)
            || !slots.contains_key(to)
            || Some(to) == text_id
        {
            return Err(invalid());
        }
        if Some(from) == text_id {
            if edge["toPort"] != "prompt" || target.replace(to).is_some() {
                return Err(invalid());
            }
        } else {
            let inputs = parents.entry(to).or_default();
            if edge["toPort"] != "referenceImages" || inputs.contains(&from) {
                return Err(invalid());
            }
            inputs.push(from);
        }
    }
    if text.is_some() != target.is_some() {
        return Err(invalid());
    }
    let mut links = document["connections"].as_array().cloned().unwrap_or_default();
    let mut steps = Vec::new();
    let mut positions = HashMap::new();
    for node in &order {
        let id = string(&node["id"]);
        let config = &node["config"];
        if config.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "modelOption" | "prompt" | "size" | "quality"))
        }) || ["modelOption", "size", "quality"]
            .iter()
            .any(|k| string(&config[*k]).trim().is_empty())
        {
            return Err(AppError::bad_request("请明确设置图片模型、尺寸和质量"));
        }
        let slot = slot_ids[id];
        let upstream = parents.get(id).map(Vec::as_slice).unwrap_or_default();
        let mut incoming = HashMap::new();
        let mut indices = Vec::new();
        let mut bound = false;
        for (i, link) in links.iter().enumerate() {
            let from = string(&link["fromNodeId"]);
            let to = string(&link["toNodeId"]);
            if let Some(text) = text_id {
                let input = slot_ids[text];
                if to == input || (from == input && to != slot_ids[target.ok_or_else(invalid)?]) {
                    return Err(invalid());
                }
                if to == slot && from == input {
                    if bound {
                        return Err(invalid());
                    }
                    bound = true;
                    continue;
                }
            }
            if to == slot {
                if incoming.insert(from.to_owned(), link.clone()).is_some() {
                    return Err(invalid());
                }
                indices.push(i);
            }
        }
        if indices.len() != upstream.len() || bound != (Some(id) == target) {
            return Err(invalid());
        }
        let mut refs = Vec::new();
        for (i, previous) in upstream.iter().enumerate() {
            let reference = slot_ids[previous];
            let edge = incoming.remove(reference).ok_or_else(invalid)?;
            if !first && links[indices[i]] != edge {
                return Err(invalid());
            }
            links[indices[i]] = edge;
            refs.push(*positions.get(previous).ok_or_else(invalid)?);
        }
        let prompt = prompt(config, if bound { text } else { None })?;
        let metadata = json!({"workflowSlot":slots[id]["metadata"]["workflowSlot"],"nodeRole":"result","status":"idle",
            "model":config["modelOption"],"prompt":prompt,"composerContent":prompt,
            "size":config["size"],"quality":config["quality"],"count":"1"});
        positions.insert(id, steps.len());
        steps.push(Step {
            node: id.to_owned(),
            slot: slot.to_owned(),
            metadata,
            parents: refs,
            title: string(&node["title"]).to_owned(),
        });
    }
    let mut ids = HashSet::new();
    for output in array(definition, "outputNodeIds")? {
        if !positions.contains_key(string(output)) || !ids.insert(string(output)) {
            return Err(invalid());
        }
    }
    if ids.is_empty() {
        return Err(invalid());
    }
    if first {
        document["connections"] = Value::Array(links)
    }
    Ok(steps)
}

pub(super) fn slot<'a>(doc: &'a Value, id: &str) -> Result<&'a Value, AppError> {
    let mut matching = array(doc, "nodes")?
        .iter()
        .filter(|n| n["id"] == id && n["type"] == "image");
    let node = matching.next().ok_or_else(invalid)?;
    if matching.next().is_some() {
        return Err(invalid());
    }
    Ok(&node["metadata"])
}

pub(super) fn prepare(doc: &mut Value, step: &Step, retry: Option<&str>) -> Result<(), AppError> {
    let meta = slot(doc, &step.slot)?;
    if let Some(task) = retry {
        if meta["taskId"] != task
            || ["model", "prompt", "composerContent", "size", "quality", "count"]
                .iter()
                .any(|key| meta[*key] != step.metadata[*key])
            || ["resourceId", "storageKey", "url", "assetId", "content"]
                .iter()
                .any(|k| !string(&meta[*k]).is_empty())
        {
            return Err(AppError::conflict("原任务节点已变化，不能覆盖"));
        }
    } else if !empty_slot(meta) {
        return Err(AppError::conflict("图片槽位已有内容，不能覆盖"));
    }
    let node = doc["nodes"]
        .as_array_mut()
        .and_then(|items| items.iter_mut().find(|n| n["id"] == step.slot))
        .ok_or_else(invalid)?;
    node["metadata"] = step.metadata.clone();
    Ok(())
}
