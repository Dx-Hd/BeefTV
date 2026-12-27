//! 画布工作流后台 DAG 拓扑执行器：将 `queued` 的运行记录按拓扑顺序分发至文本模型或 `TaskWorker`。

#[path = "workflow_video.rs"]
mod workflow_video;

mod outputs;
use crate::{AppState, routes_canvas_workflows::parse_run_state};
use beeftv_db::{
    DbError,
    models::{CanvasWorkflowRunRow, TaskRow},
    repo,
    repo::{CreateTaskInput, workflow_runs},
};
pub(crate) use outputs::project_outputs;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_millis(400);

pub(crate) fn resume(state: AppState) {
    tokio::spawn(async move {
        let Ok(ids) = workflow_runs::active_runs(state.db.pool(), &state.workspace_id).await else {
            tracing::error!("无法读取待恢复的工作流");
            return;
        };
        for id in ids {
            match repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id).await {
                Ok(Some(row)) if matches!(row.status.as_str(), "queued" | "running") => {
                    spawn_workflow_run(state.clone(), row)
                }
                Err(_) => tracing::warn!(run_id=%id,"工作流恢复读取失败"),
                _ => {}
            }
        }
    });
}

pub(crate) fn spawn_workflow_run(state: AppState, row: CanvasWorkflowRunRow) {
    beeftv_tasks::diagnostics::child(async move {
        let run_id = row.id.clone();
        if let Err(err) = execute_workflow_run(state, row).await {
            tracing::warn!(run_id = %run_id, error = %err, "workflow run executor terminated with error");
        }
    });
}

pub(crate) fn topo_order(definition: &Value) -> Result<Vec<Value>, String> {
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
            adj.entry(from.to_string())
                .or_default()
                .push(to.to_string());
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
    values: HashMap<String, Value>,
    prompt: String,
    ref_images: Vec<Value>,
    ref_videos: Vec<Value>,
    ref_audios: Vec<Value>,
}

fn collect_step_inputs(
    node: &Value,
    edges: &[Value],
    outputs: &HashMap<String, Value>,
) -> StepInputs {
    let node_id = node.get("id").and_then(Value::as_str).unwrap_or("");
    let cfg = node.get("config").or_else(|| node.get("params"));
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut values = HashMap::new();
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
        values.insert(from_id.to_owned(), upstream.clone());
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
        values,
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
) -> Result<(String, String, String), String> {
    let stored = beeftv_core::model_config::load(data_dir)
        .map_err(|err| err.public_message().to_string())?;
    let cfg = &stored.config;
    let channels = cfg
        .get("channels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if kind == "text" && model_option.trim().is_empty() {
        let configured = ["assistantModel", "textModel", "model", "activeModelId"]
            .iter()
            .find_map(|key| {
                cfg[*key]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
            });
        if let Some(model) = configured.and_then(|id| id.strip_prefix("beeftv::")) {
            if model.trim().is_empty() {
                return Err("未指定文本模型名称".into());
            }
            return Ok(("beeftv".into(), model.trim().into(), "beeftv".into()));
        }
        let resolved = beeftv_agent::resolve_text_model(data_dir)
            .await
            .map_err(|err| err.message().to_owned())?;
        let provider = channels
            .iter()
            .find(|c| c["id"] == resolved.channel_id)
            .and_then(|c| c["provider"].as_str())
            .unwrap_or(&resolved.channel_id)
            .to_owned();
        return Ok((provider, resolved.model, resolved.channel_id));
    }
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
    if explicit_ch == Some("beeftv") && !clean_model.is_empty() {
        return Ok(("beeftv".into(), clean_model.to_owned(), "beeftv".into()));
    }

    let ch = channels.iter().find(|c| {
        if !c.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            return false;
        }
        let cid = c.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(target) = explicit_ch {
            return cid == target;
        }
        if !clean_model.is_empty() {
            let has_m = c.get("models").and_then(Value::as_array).is_some_and(|a| {
                a.iter()
                    .any(|m| m.as_str().map(str::trim) == Some(clean_model))
            });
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
    let channel_id = ch_obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or("模型渠道缺少标识，请重新保存配置")?
        .to_owned();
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
    Ok((provider, model, channel_id))
}

async fn request(
    state: &AppState,
    run: &str,
    node: &Value,
    kind: &str,
    inputs: StepInputs,
) -> Result<CreateTaskInput, String> {
    let frozen = crate::routes_canvas_workflows::definition::recipes::materialize(
        state,
        run,
        node,
        &inputs.values,
    )
    .await?;
    let StepInputs {
        prompt,
        ref_images,
        ref_videos,
        ref_audios,
        ..
    } = inputs;
    for (media, refs) in [
        ("image", &ref_images),
        ("video", &ref_videos),
        ("audio", &ref_audios),
    ] {
        for item in refs {
            outputs::ready(
                state,
                item["resourceId"].as_str().unwrap_or_default(),
                media,
            )
            .await?;
        }
    }
    let cfg = node
        .get("config")
        .or_else(|| node.get("params"))
        .unwrap_or(&Value::Null);
    let option = cfg["modelOption"].as_str().unwrap_or_default();
    let (provider, model, channel) =
        resolve_media_channel(state.db.data_dir(), kind, option).await?;
    let mut config = json!({"model":model,"channelId":channel,"provider":provider});
    for key in [
        "size",
        "quality",
        "videoSeconds",
        "vquality",
        "seed",
        "count",
    ] {
        if cfg[key].is_number() || cfg[key].is_string() {
            config[key] = cfg[key].clone();
        }
    }
    if channel == "beeftv" {
        config["credentialRef"] = json!("beeftv");
    }
    let mut body = json!({"prompt":prompt,"mode":kind,"config":config,
        "referenceImages":ref_images,"referenceVideos":ref_videos,"referenceAudios":ref_audios});
    let mut operation = format!("generate.{kind}");
    if let Some((input, original)) = frozen {
        body = input;
        if !original.is_empty() {
            operation = original;
        }
    }
    let prompt = body["prompt"].as_str().unwrap_or_default().to_string();
    body["metadata"]["source"] = json!("canvas-workflow");
    body["metadata"]["clientOperationId"] = json!(workflow_runs::step_operation(
        run,
        node["id"].as_str().unwrap_or_default()
    ));
    body["metadata"]["nodeId"] = node["id"].clone();
    let task_type = format!("canvas_{kind}");
    beeftv_tasks::worker::bind_managed_task(state.db.data_dir(), &task_type, &model, &mut body)
        .map_err(|e| e.public_message().to_string())?;
    Ok(CreateTaskInput {
        project_id: String::new(),
        client_operation_id: None,
        task_type,
        prompt,
        operation,
        provider,
        model,
        input_json: body.to_string(),
    })
}

async fn poll(
    state: &AppState,
    row: &CanvasWorkflowRunRow,
    kind: &str,
    mut task: TaskRow,
) -> Result<Value, String> {
    loop {
        match task.status.as_str() {
            "succeeded" => return outputs::task_output(state, kind, &task).await,
            "failed" | "cancelled" => {
                return Err(if task.error.trim().is_empty() {
                    "任务已失败或取消".into()
                } else {
                    task.error
                });
            }
            "running" | "queued" => {}
            _ => return Err("原任务状态不可用，请核对任务记录".into()),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
        if !is_current(state, row).await? {
            // Selecting an independent branch supersedes this executor but keeps the task.
            return Err("工作流状态已更新".into());
        }
        task = repo::get_task(state.db.pool(), &state.workspace_id, &task.id)
            .await
            .map_err(|_| "无法读取原任务")?
            .ok_or("原任务记录缺失，已停止重新提交")?;
    }
}

async fn generate(
    state: &AppState,
    row: &mut CanvasWorkflowRunRow,
    run: &mut Map<String, Value>,
    node: &Value,
    kind: &str,
    inputs: StepInputs,
) -> Result<Value, String> {
    let id = node["id"].as_str().unwrap_or_default();
    let operation = workflow_runs::step_operation(&row.id, id);
    let resuming = run["steps"].as_array().is_some_and(|a| {
        a.iter()
            .any(|s| s["nodeId"] == id && (s["status"] == "running" || s["taskId"].is_string()))
    });
    let input = if resuming {
        Err("原任务回执不可用，未重复生成".into())
    } else if node["operationId"]
        .as_str()
        .is_some_and(|op| op.ends_with(".ai-upscale"))
    {
        let refs = if kind == "image" {
            &inputs.ref_images
        } else {
            &inputs.ref_videos
        };
        let [resource] = refs.as_slice() else {
            return Err("超分步骤需要一个原素材".into());
        };
        crate::routes_media_upscale::workflow_task(
            state,
            node,
            resource["resourceId"].as_str().ok_or("素材未保存")?,
            operation,
        )
        .await
    } else {
        let mut inputs = inputs;
        if node["operationId"] == "image.describe" {
            if inputs.ref_images.len() != 1 {
                return Err("反推提示词需要一张图片".into());
            }
            if inputs.prompt.trim().is_empty() {
                inputs.prompt="请根据参考图片反推一段适合用于 AI 生图的提示词。只输出提示词正文，不要解释。覆盖主体、构图、风格、光线、色彩、材质、镜头和氛围。".into();
            }
        }
        request(state, &row.id, node, kind, inputs).await
    };
    let task = workflow_runs::admit(state.db.pool(), row, id, kind, input)
        .await
        .map_err(|err| match err {
            DbError::Invalid(msg) | DbError::Conflict(msg) => msg,
            _ => "无法保存工作流步骤的原任务回执".to_string(),
        })?;
    *run = parse_run_state(&row.state_json);
    if task.status == "queued" {
        state.worker.notify();
    }
    poll(state, row, kind, task).await
}

async fn execute_workflow_run(
    state: AppState,
    mut row: CanvasWorkflowRunRow,
) -> Result<(), String> {
    if row.user_id != state.workspace_id || !matches!(row.status.as_str(), "queued" | "running") {
        return Ok(());
    }
    let definition: Value =
        serde_json::from_str(&row.definition_json).map_err(|_| "无法读取工作流定义")?;
    let mut edges = definition["edges"].as_array().cloned().unwrap_or_default();
    edges.sort_by_key(|e| e["order"].as_u64().unwrap_or(0));
    let mut run = parse_run_state(&row.state_json);
    let ordered = match topo_order(&definition) {
        Ok(nodes) => nodes,
        Err(e) => {
            run.insert("error".into(), json!(e));
            save_state(&state, &mut row, "failed", &run).await?;
            return Ok(());
        }
    };
    if !save_state(&state, &mut row, "running", &run).await? {
        return Ok(());
    }
    let mut values = outputs::completed(&run);
    for node in &ordered {
        let id = node["id"].as_str().ok_or("缺少步骤标识")?;
        let step = run["steps"]
            .as_array()
            .and_then(|s| s.iter().find(|step| step["nodeId"] == id));
        let Some(step) = step else {
            run.insert("error".into(), json!("工作流步骤记录缺失，已停止执行"));
            save_state(&state, &mut row, "failed", &run).await?;
            return Ok(());
        };
        if matches!(
            step["status"].as_str(),
            Some("succeeded" | "waiting_selection")
        ) {
            continue;
        }
        if edges.iter().any(|e| {
            e["toNodeId"] == id
                && !values.contains_key(e["fromNodeId"].as_str().unwrap_or_default())
        }) {
            continue;
        }
        let operation = node["operationId"].as_str().unwrap_or_default();
        let inputs = collect_step_inputs(node, &edges, &values);
        let result = match operation {
            "image.select" => outputs::choices(&state, id, &edges, &values).await,
            "generate.image" | "generate.video" | "generate.audio" | "generate.text"
            | "image.describe" | "image.ai-upscale" | "video.ai-upscale" => {
                let kind = node["mediaType"].as_str().ok_or("缺少操作输出类型")?;
                generate(&state, &mut row, &mut run, node, kind, inputs).await
            }
            "video.trim" | "video.merge" | "image.crop" | "image.resize" | "video.crop"
            | "video.frame" | "video.audio" => {
                update_step_field(
                    &mut run,
                    id,
                    Map::from_iter([("status".into(), json!("running"))]),
                );
                if !save_state(&state, &mut row, "running", &run).await? {
                    return Ok(());
                }
                let sources = if operation.starts_with("image.") {
                    &inputs.ref_images
                } else {
                    &inputs.ref_videos
                };
                workflow_video::execute(&state, &row, node, sources).await
            }
            _ => Err(format!("不支持的工作流操作: {operation}")),
        };
        let mut patch = Map::new();
        let mut failed = false;
        match result {
            Ok(out) => {
                let multiple = out["candidates"]
                    .as_array()
                    .is_some_and(|arr| arr.len() > 1);
                for key in ["resourceId", "text", "taskId", "candidates", "outputIndex"] {
                    if let Some(v) = out.get(key) {
                        patch.insert(key.into(), v.clone());
                    }
                }
                if operation == "image.select" && multiple {
                    patch.insert("status".into(), json!("waiting_selection"));
                } else if multiple
                    && edges
                        .iter()
                        .filter(|edge| edge["fromNodeId"] == id)
                        .any(|edge| {
                            !ordered.iter().any(|target| {
                                target["id"] == edge["toNodeId"]
                                    && target["operationId"] == "image.select"
                            })
                        })
                {
                    patch.insert(
                        "error".into(),
                        json!("多张生成图片请先连接「选择图片结果」"),
                    );
                    failed = true;
                } else {
                    patch.insert("status".into(), json!("succeeded"));
                    patch.insert("output".into(), out.clone());
                    values.insert(id.to_owned(), out);
                }
            }
            Err(error) => {
                patch.insert("error".into(), json!(error));
                failed = true;
            }
        }
        if failed {
            run.insert("error".into(), patch["error"].clone());
            patch.insert("status".into(), json!("failed"));
        }
        update_step_field(&mut run, id, patch);
        project_outputs(&definition, &mut run);
        let status = if failed { "failed" } else { "running" };
        if !save_state(&state, &mut row, status, &run).await? || failed {
            return Ok(());
        }
    }
    run.remove("error");
    let status = if project_outputs(&definition, &mut run) {
        "succeeded"
    } else if run["steps"]
        .as_array()
        .is_some_and(|steps| steps.iter().any(|s| s["status"] == "waiting_selection"))
    {
        "running"
    } else {
        run.insert("error".into(), json!("缺少上游工作流输入，已停止执行"));
        "failed"
    };
    save_state(&state, &mut row, status, &run).await?;
    Ok(())
}
