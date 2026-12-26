//! 画布工作流后台 DAG 拓扑执行器：将 `queued` 的运行记录按拓扑顺序分发至文本模型或 `TaskWorker`。

#[path = "workflow_video.rs"]
mod workflow_video;

use crate::{routes_canvas_workflows::parse_run_state, AppState};
use beeftv_core::crypto;
use beeftv_db::{models::CanvasWorkflowRunRow, repo, repo::CreateTaskInput};
use beeftv_providers::client::{
    stream_openai_chat_completions, ChatMessage, SafeHttpClient, TextGenerationRequest,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;
use uuid::Uuid;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_TASK_POLLS: usize = 600;

pub(crate) fn spawn_workflow_run(state: AppState, row: CanvasWorkflowRunRow) {
    tokio::spawn(async move {
        let run_id = row.id.clone();
        if let Err(err) = execute_workflow_run(state, row).await {
            tracing::warn!(run_id = %run_id, error = %err, "workflow run executor terminated with error");
        }
    });
}

fn topo_order(definition: &Value) -> Result<Vec<Value>, String> {
    let nodes = definition
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let edges = definition
        .get("edges")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut exec_nodes: HashMap<String, Value> = HashMap::new();
    for node in &nodes {
        let role = node.get("role").and_then(Value::as_str).unwrap_or("");
        if matches!(role, "operation" | "generation" | "depth")
            && let Some(id) = node.get("id").and_then(Value::as_str)
        {
            exec_nodes.insert(id.to_string(), node.clone());
        }
    }

    let mut indegree: HashMap<String, usize> = exec_nodes.keys().map(|k| (k.clone(), 0)).collect();
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    for edge in &edges {
        let from = edge.get("fromNodeId").and_then(Value::as_str).unwrap_or("");
        let to = edge.get("toNodeId").and_then(Value::as_str).unwrap_or("");
        if exec_nodes.contains_key(from) && exec_nodes.contains_key(to) {
            adj.entry(from.to_string()).or_default().push(to.to_string());
            if let Some(d) = indegree.get_mut(to) {
                *d += 1;
            }
        }
    }

    let mut queue: VecDeque<String> = nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(Value::as_str))
        .filter(|id| indegree.get(*id) == Some(&0))
        .map(ToString::to_string)
        .collect();

    let mut ordered = Vec::new();
    while let Some(id) = queue.pop_front() {
        if let Some(node) = exec_nodes.get(&id) {
            ordered.push(node.clone());
        }
        if let Some(nexts) = adj.get(&id) {
            for next in nexts {
                if let Some(d) = indegree.get_mut(next) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        queue.push_back(next.clone());
                    }
                }
            }
        }
    }

    if ordered.len() != exec_nodes.len() {
        return Err("工作流存在循环依赖，无法执行".to_string());
    }
    Ok(ordered)
}

fn update_step_field(state_map: &mut Map<String, Value>, node_id: &str, patch: Map<String, Value>) {
    if let Some(steps) = state_map.get_mut("steps").and_then(Value::as_array_mut)
        && let Some(step) = steps
            .iter_mut()
            .find(|s| s.get("nodeId").and_then(Value::as_str) == Some(node_id))
            .and_then(Value::as_object_mut)
    {
        for (k, v) in patch {
            step.insert(k, v);
        }
    }
}

async fn save_state(
    state: &AppState,
    row: &mut CanvasWorkflowRunRow,
    status: &str,
    state_map: &Map<String, Value>,
) -> Result<bool, String> {
    let snapshot = serde_json::to_string(state_map).map_err(|_| "无法序列化工作流状态")?;
    repo::transition_workflow_run(state.db.pool(), row, status, snapshot)
        .await
        .map_err(|_| "无法保存工作流状态".into())
}

async fn is_current(state: &AppState, row: &CanvasWorkflowRunRow) -> Result<bool, String> {
    let current = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &row.id)
        .await
        .map_err(|_| "无法核对工作流状态")?;
    Ok(current.is_some_and(|r| {
        r.status == row.status && r.updated_at == row.updated_at && r.state_json == row.state_json
    }))
}

struct StepInputs {
    prompt: String,
    ref_images: Vec<Value>,
    ref_videos: Vec<Value>,
    ref_audios: Vec<Value>,
}

fn collect_step_inputs(node: &Value, edges: &[Value], outputs: &HashMap<String, Value>) -> StepInputs {
    let node_id = node.get("id").and_then(Value::as_str).unwrap_or("");
    let cfg = node.get("config").or_else(|| node.get("params"));
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut ref_images = Vec::new();
    let mut ref_videos = Vec::new();
    let mut ref_audios = Vec::new();

    for edge in edges {
        if edge.get("toNodeId").and_then(Value::as_str) != Some(node_id) {
            continue;
        }
        let from_id = edge.get("fromNodeId").and_then(Value::as_str).unwrap_or("");
        let Some(upstream) = outputs.get(from_id) else {
            continue;
        };
        if let Some(text) = upstream
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            prompt_parts.push(text.trim().to_string());
        } else if let Some(id) = upstream.get("resourceId").and_then(Value::as_str) {
            let media_type = upstream
                .get("mediaType")
                .and_then(Value::as_str)
                .unwrap_or("image");
            let entry = json!({ "resourceId": id, "storageKey": format!("resource:{id}") });
            match media_type {
                "video" => ref_videos.push(entry),
                "audio" => ref_audios.push(entry),
                _ => ref_images.push(entry),
            }
        }
    }

    if let Some(p) = cfg
        .and_then(|c| c.get("prompt"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        prompt_parts.push(p.trim().to_string());
    }

    StepInputs {
        prompt: prompt_parts.join("\n\n"),
        ref_images,
        ref_videos,
        ref_audios,
    }
}

async fn resolve_media_channel(
    data_dir: &std::path::Path,
    kind: &str,
    model_option: &str,
) -> Result<(String, String, String, String), String> {
    let raw = tokio::fs::read_to_string(data_dir.join("model-config.json"))
        .await
        .map_err(|_| "未配置可用的模型渠道，请先在设置中配置对应模型".to_string())?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|_| "模型配置文件格式无效，请重新保存设置".to_string())?;
    let cfg = val.get("config").unwrap_or(&val);
    let channels = cfg
        .get("channels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let desired_model = if !model_option.trim().is_empty() {
        model_option.trim()
    } else {
        let key = match kind {
            "video" => "videoModel",
            "audio" => "audioModel",
            _ => "imageModel",
        };
        cfg.get(key).and_then(Value::as_str).unwrap_or("").trim()
    };
    let (explicit_ch, clean_model) = match desired_model.split_once("::") {
        Some((ch, m)) => (Some(ch.trim()), m.trim()),
        None => (None, desired_model),
    };

    let ch = channels.iter().find(|c| {
        if !c.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            return false;
        }
        let cid = c.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(target) = explicit_ch {
            return cid == target;
        }
        if !clean_model.is_empty() {
            let has_m = c
                .get("models")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|m| m.as_str().map(str::trim) == Some(clean_model)));
            if has_m {
                return true;
            }
        }
        false
    });

    let Some(ch_obj) = ch.and_then(Value::as_object) else {
        return Err("未配置可用的模型渠道，请先在设置中配置对应模型".to_string());
    };
    let base_url = ch_obj
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if base_url.is_empty() {
        return Err("对应模型渠道缺少 baseUrl".to_string());
    }
    let api_key = if let Some(enc) = ch_obj
        .get("apiKeyEncrypted")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        crypto::decrypt(data_dir, enc).map_err(|_| "模型渠道密钥解密失败".to_string())?
    } else {
        ch_obj
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let provider = ch_obj
        .get("provider")
        .or_else(|| ch_obj.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("custom")
        .to_string();
    let model = if clean_model.is_empty() {
        return Err("未指定可用的模型名称".to_string());
    } else {
        clean_model.to_string()
    };
    Ok((provider, model, base_url, api_key))
}

async fn execute_step_text(state: &AppState, prompt: &str) -> Result<Value, String> {
    let model = beeftv_agent::resolve_text_model(state.db.data_dir())
        .await
        .map_err(|_| "未配置可用的文本模型渠道，请先在设置中配置".to_string())?;
    let client = SafeHttpClient::from_env().map_err(|_| "初始化 HTTP 客户端失败".to_string())?;
    let req = TextGenerationRequest {
        base_url: model.base_url,
        api_key: model.api_key,
        model: model.model,
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: prompt.to_string(),
        }],
        temperature: Some(0.7),
    };
    let reply = stream_openai_chat_completions(&client, &req, |_delta| async { Ok(()) })
        .await
        .map_err(|e| format!("文本模型执行失败：{e}"))?;
    Ok(json!({ "mediaType": "text", "text": reply }))
}

async fn execute_step_media(
    state: &AppState,
    row: &CanvasWorkflowRunRow,
    node: &Value,
    kind: &str,
    inputs: StepInputs,
) -> Result<Value, String> {
    let run_id = &row.id;
    let StepInputs {
        prompt,
        ref_images,
        ref_videos,
        ref_audios,
    } = inputs;
    let cfg = node.get("config").or_else(|| node.get("params"));
    let model_opt = cfg
        .and_then(|c| c.get("modelOption"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (provider, model, base_url, api_key) =
        resolve_media_channel(state.db.data_dir(), kind, model_opt).await?;
    let enc_key = if api_key.is_empty() {
        String::new()
    } else {
        crypto::encrypt(state.db.data_dir(), &api_key).map_err(|_| "任务密钥加密失败".to_string())?
    };

    let task_input = json!({
        "prompt": prompt,
        "referenceImages": ref_images,
        "referenceVideos": ref_videos,
        "referenceAudios": ref_audios,
        "config": {
            "provider": provider,
            "model": model,
            "baseUrl": base_url,
            "apiKeyEncrypted": enc_key,
            "size": cfg.and_then(|c| c.get("size")).cloned().unwrap_or(Value::Null),
            "quality": cfg.and_then(|c| c.get("quality")).cloned().unwrap_or(Value::Null),
            "videoSeconds": cfg.and_then(|c| c.get("videoSeconds")).cloned().unwrap_or(Value::Null),
            "vquality": cfg.and_then(|c| c.get("vquality")).cloned().unwrap_or(Value::Null),
        }
    });

    let task = repo::create_task(
        state.db.pool(),
        &state.workspace_id,
        CreateTaskInput {
            project_id: String::new(),
            client_operation_id: Some(format!(
                "wf:{run_id}:{}:{}",
                node.get("id").and_then(Value::as_str).unwrap_or(""),
                Uuid::new_v4().simple()
            )),
            task_type: format!("canvas_{kind}"),
            prompt: prompt.to_string(),
            operation: format!("generate.{kind}"),
            provider,
            model,
            input_json: task_input.to_string(),
        },
    )
    .await
    .map_err(|e| format!("创建任务失败：{e}"))?;
    state.worker.notify();

    for _ in 0..MAX_TASK_POLLS {
        tokio::time::sleep(POLL_INTERVAL).await;
        if !is_current(state, row).await? {
            let _ = repo::cancel_task(state.db.pool(), &state.workspace_id, &task.id).await;
            return Err("工作流已取消".to_string());
        }
        let Some(cur_task) = repo::get_task(state.db.pool(), &state.workspace_id, &task.id)
            .await
            .map_err(|e| format!("查询任务失败：{e}"))?
        else {
            return Err("任务记录不存在".to_string());
        };
        match cur_task.status.as_str() {
            "succeeded" => {
                let res_val: Value =
                    serde_json::from_str(&cur_task.result_json).unwrap_or_else(|_| json!({}));
                let first = res_val
                    .get("outputs")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first());
                let resource_id = first
                    .and_then(|o| o.get("resourceId"))
                    .or_else(|| res_val.get("resourceId"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let url = first
                    .and_then(|o| o.get("url"))
                    .or_else(|| res_val.get("url"))
                    .cloned()
                    .unwrap_or(Value::Null);
                return Ok(json!({
                    "mediaType": kind,
                    "taskId": cur_task.id,
                    "resourceId": resource_id,
                    "url": url,
                }));
            }
            "failed" | "cancelled" => {
                let msg = if cur_task.error.trim().is_empty() {
                    "下游任务执行失败".to_string()
                } else {
                    cur_task.error
                };
                return Err(msg);
            }
            _ => continue,
        }
    }
    Err("等待任务完成超时".to_string())
}

async fn execute_workflow_run(state: AppState, mut row: CanvasWorkflowRunRow) -> Result<(), String> {
    let definition: Value = serde_json::from_str(&row.definition_json).map_err(|_| "无法读取工作流定义")?;
    let mut edges = definition["edges"].as_array().cloned().unwrap_or_default();
    edges.sort_by_key(|e| e["order"].as_u64().unwrap_or(0));
    let mut state_map = parse_run_state(&row.state_json);
    let ordered = match topo_order(&definition) {
        Ok(list) => list,
        Err(err) => {
            state_map.insert("error".to_string(), json!(err));
            let _ = save_state(&state, &mut row, "failed", &state_map).await?;
            return Ok(());
        }
    };

    let mut node_outputs: HashMap<String, Value> = HashMap::new();
    if let Some(inputs) = state_map.get("inputs").and_then(Value::as_object) {
        for (k, v) in inputs {
            node_outputs.insert(k.clone(), v.clone());
        }
    }
    let mut succeeded_ids: HashSet<String> = HashSet::new();
    if let Some(steps) = state_map.get("steps").and_then(Value::as_array) {
        for step in steps {
            if step.get("status").and_then(Value::as_str) == Some("succeeded")
                && let Some(nid) = step.get("nodeId").and_then(Value::as_str)
            {
                succeeded_ids.insert(nid.to_string());
                if let Some(out) = step.get("output") {
                    node_outputs.insert(nid.to_string(), out.clone());
                }
            }
        }
    }

    if !save_state(&state, &mut row, "running", &state_map).await? {
        return Ok(());
    }

    for node in &ordered {
        let node_id = node.get("id").and_then(Value::as_str).unwrap_or("");
        if node_id.is_empty() || succeeded_ids.contains(node_id) {
            continue;
        }
        let mut running_patch = Map::new();
        running_patch.insert("status".to_string(), json!("running"));
        update_step_field(&mut state_map, node_id, running_patch);
        if !save_state(&state, &mut row, "running", &state_map).await? {
            return Ok(());
        }

        let op_id = node
            .get("operationId")
            .or_else(|| node.get("operation"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let inputs = collect_step_inputs(node, &edges, &node_outputs);

        let result = match op_id {
            "generate.text" => execute_step_text(&state, &inputs.prompt).await,
            "generate.image" => execute_step_media(&state, &row, node, "image", inputs).await,
            "generate.video" => execute_step_media(&state, &row, node, "video", inputs).await,
            "generate.audio" => execute_step_media(&state, &row, node, "audio", inputs).await,
            "video.trim" | "video.merge" => {
                workflow_video::execute(&state, &row, node, &inputs.ref_videos).await
            }
            _ => Err(format!("不支持的工作流操作: {op_id}")),
        };

        match result {
            Ok(out_val) => {
                let mut ok_patch = Map::new();
                ok_patch.insert("status".to_string(), json!("succeeded"));
                ok_patch.insert("output".to_string(), out_val.clone());
                for key in ["resourceId", "text", "taskId"] {
                    if let Some(value) = out_val.get(key).filter(|v| !v.is_null()) {
                        ok_patch.insert(key.to_string(), value.clone());
                    }
                }
                update_step_field(&mut state_map, node_id, ok_patch);
                node_outputs.insert(node_id.to_string(), out_val);
                succeeded_ids.insert(node_id.to_string());
                if !save_state(&state, &mut row, "running", &state_map).await? {
                    return Ok(());
                }
            }
            Err(err_msg) => {
                let mut fail_patch = Map::new();
                fail_patch.insert("status".to_string(), json!("failed"));
                fail_patch.insert("error".to_string(), json!(err_msg));
                update_step_field(&mut state_map, node_id, fail_patch);
                state_map.insert("error".to_string(), json!(err_msg));
                let _ = save_state(&state, &mut row, "failed", &state_map).await?;
                return Ok(());
            }
        }
    }

    let output_ids: Vec<String> = definition
        .get("outputNodeIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let final_outputs: Vec<Value> = if !output_ids.is_empty() {
        output_ids
            .iter()
            .filter_map(|id| {
                node_outputs.get(id).map(|out| {
                    let mut m = out.as_object().cloned().unwrap_or_default();
                    m.insert("nodeId".to_string(), json!(id));
                    Value::Object(m)
                })
            })
            .collect()
    } else if let Some(last) = ordered.last().and_then(|n| n.get("id").and_then(Value::as_str)) {
        node_outputs
            .get(last)
            .map(|out| {
                let mut m = out.as_object().cloned().unwrap_or_default();
                m.insert("nodeId".to_string(), json!(last));
                Value::Object(m)
            })
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };

    state_map.insert("outputs".to_string(), Value::Array(final_outputs));
    state_map.remove("error");
    let _ = save_state(&state, &mut row, "succeeded", &state_map).await?;
    Ok(())
}
