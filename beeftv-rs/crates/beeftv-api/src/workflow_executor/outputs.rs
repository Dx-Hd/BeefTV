use super::{AppState, HashMap, HashSet, Map, Value, json, repo};
use beeftv_db::models::TaskRow;
use std::collections::BTreeMap;

pub(super) async fn ready(state: &AppState, id: &str, kind: &str) -> Result<(), String> {
    let resource = repo::get_resource(state.db.pool(), &state.workspace_id, id)
        .await
        .map_err(|_| "工作流素材查询失败")?;
    if !resource.is_some_and(|r| r.status == "ready" && r.kind == kind) {
        return Err(format!("工作流{kind}素材不存在、未就绪或类型不匹配"));
    }
    Ok(())
}

fn resource_id(value: &Value) -> Option<&str> {
    value["resourceId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| value["storageKey"].as_str()?.strip_prefix("resource:"))
        .or_else(|| {
            value["url"]
                .as_str()?
                .strip_prefix("/api/resources/")?
                .split('/')
                .next()
        })
        .filter(|s| !s.is_empty())
}

pub(super) async fn task_output(
    state: &AppState,
    kind: &str,
    task: &TaskRow,
) -> Result<Value, String> {
    let result: Value =
        serde_json::from_str(&task.result_json).map_err(|_| "无法读取原任务产物")?;
    if kind == "text" {
        let text = result["text"]
            .as_str()
            .or_else(|| result["outputs"][0]["text"].as_str())
            .filter(|s| !s.is_empty())
            .ok_or("原任务没有可用的文本结果")?;
        return Ok(json!({"mediaType":"text","text":text,"taskId":task.id}));
    }
    let slots = result["deliverySlots"].as_array();
    let mut items = BTreeMap::new();
    let list = result["outputs"]
        .as_array()
        .filter(|v| !v.is_empty())
        .or_else(|| result["images"].as_array().filter(|v| !v.is_empty()));
    if let Some(outputs) = list {
        if slots.is_some_and(|s| s.len() != outputs.len())
            || result["expectedOutputs"]
                .as_u64()
                .is_some_and(|n| n > outputs.len() as u64)
        {
            return Err("原任务产物尚未完整保存，请先取回原结果".into());
        }
        for (index, out) in outputs.iter().enumerate() {
            let original = out["outputIndex"]
                .as_u64()
                .or_else(|| slots?.get(index)?.as_u64())
                .unwrap_or(index as u64);
            if out
                .get("mediaType")
                .or_else(|| out.get("kind"))
                .and_then(Value::as_str)
                .is_some_and(|s| s != kind)
            {
                return Err("原任务返回了不匹配的媒体类型".into());
            }
            let fallback = if kind == "image" {
                &result["images"][index]
            } else {
                &result[kind]
            };
            let id = resource_id(out)
                .or_else(|| resource_id(fallback))
                .ok_or("原任务产物缺失，请检查任务交付记录")?;
            if items.insert(original, id).is_some() {
                return Err("原任务结果序号重复，无法选图".into());
            }
        }
    } else {
        let id = resource_id(&result)
            .or_else(|| resource_id(&result[kind]))
            .ok_or("任务完成但没有可用的持久结果")?;
        items.insert(0, id);
    }
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for (index, id) in items {
        if !seen.insert(id) {
            continue;
        }
        ready(state, id, kind).await?;
        candidates.push(json!({"resourceId":id,"outputIndex":index}));
    }
    let mut out = json!({"mediaType":kind,"taskId":task.id});
    if candidates.len() == 1 {
        out["resourceId"] = candidates[0]["resourceId"].clone();
        out["outputIndex"] = candidates[0]["outputIndex"].clone();
    } else if kind != "image" {
        return Err("此类工作流步骤只支持一个媒体结果".into());
    }
    if kind == "image" {
        out["candidates"] = Value::Array(candidates)
    }
    Ok(out)
}

/// For a selected source only its chosen value may flow into a subsequent selector.
pub(super) async fn choices(
    state: &AppState,
    id: &str,
    edges: &[Value],
    values: &HashMap<String, Value>,
) -> Result<Value, String> {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for edge in edges.iter().filter(|e| e["toNodeId"] == id) {
        let source = edge["fromNodeId"].as_str().unwrap_or_default();
        let original = values.get(source).ok_or("缺少上游图片结果")?;
        let set = if original["resourceId"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        {
            std::slice::from_ref(original)
        } else {
            original["candidates"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        for (index, value) in set.iter().enumerate() {
            let resource = value["resourceId"].as_str().ok_or("候选图片缺少资源标识")?;
            if !seen.insert(resource) {
                continue;
            }
            ready(state, resource, "image").await?;
            let slot = value["outputIndex"].as_u64().unwrap_or(index as u64);
            candidates
                .push(json!({"resourceId":resource,"outputIndex":slot,"sourceNodeId":source}));
        }
    }
    if candidates.is_empty() {
        return Err("上游没有可选择的图片".into());
    }
    let mut output = json!({"mediaType":"image"});
    if candidates.len() == 1 {
        output["resourceId"] = candidates[0]["resourceId"].clone();
        output["outputIndex"] = candidates[0]["outputIndex"].clone();
    }
    output["candidates"] = Value::Array(candidates);
    Ok(output)
}

pub(super) fn completed(state: &Map<String, Value>) -> HashMap<&str, &Value> {
    let mut outputs = HashMap::new();
    if let Some(inputs) = state.get("inputs").and_then(Value::as_object) {
        for (id, value) in inputs {
            outputs.insert(id.as_str(), value);
        }
    }
    for step in state["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["status"] == "succeeded")
    {
        if let Some(id) = step["nodeId"].as_str() {
            outputs.insert(id, step.get("output").unwrap_or(step));
        }
    }
    outputs
}

pub(crate) fn project_outputs(definition: &Value, state: &mut Map<String, Value>) -> bool {
    let outputs = completed(state);
    let ids = definition["outputNodeIds"]
        .as_array()
        .map(Vec::as_slice)
        .filter(|ids| !ids.is_empty())
        .or_else(|| {
            state["steps"]
                .as_array()?
                .last()?
                .get("nodeId")
                .map(std::slice::from_ref)
        })
        .unwrap_or_default();
    let mut result = Vec::new();
    for id in ids {
        let Some(value) = outputs.get(id.as_str().unwrap_or_default()).copied() else {
            continue;
        };
        let media = value["mediaType"]
            .as_str()
            .or_else(|| {
                definition["nodes"]
                    .as_array()?
                    .iter()
                    .find(|n| n["id"] == *id)?["mediaType"]
                    .as_str()
            })
            .unwrap_or_default();
        let candidates = value["candidates"].as_array().filter(|v| v.len() > 1);
        let items = if value["resourceId"].as_str().is_none_or(str::is_empty)
            && let Some(multiple) = candidates
        {
            multiple.as_slice()
        } else {
            std::slice::from_ref(value)
        };
        for item in items {
            let mut out = json!({"nodeId":id,"mediaType":media});
            for key in ["resourceId", "text", "outputIndex", "taskId"] {
                if let Some(field) = item.get(key).filter(|v| !v.is_null()) {
                    out[key] = field.clone()
                }
            }
            result.push(out);
        }
    }
    state.insert("outputs".into(), Value::Array(result));
    state["steps"]
        .as_array()
        .is_some_and(|steps| steps.iter().all(|s| s["status"] == "succeeded"))
}
