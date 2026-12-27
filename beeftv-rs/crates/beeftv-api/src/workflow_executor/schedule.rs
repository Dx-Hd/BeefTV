//! 每轮只有一个调度器写回。允许多个已就绪的步骤同时执行，不能并行覆盖整份运行记录。
use super::*;
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use std::sync::atomic::Ordering;
use tokio::sync::broadcast;
use uuid::Uuid;

type Output = Result<Value, String>;
type Product = Result<StepProduct, String>;
type Work = BoxFuture<'static, Product>;
// SQLite 只有一个连接。调度器读写时必须让步骤独立推进，否则某个暂停轮询的
// Future 可能正持有连接。运行被取消时不能遗留本地处理器或观察器。
struct Running(tokio::task::JoinHandle<Product>);
impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Completion {
    id: String,
    attempt: String,
    result: Product,
}

#[derive(Default)]
struct Active {
    nodes: HashSet<String>,
    jobs: FuturesUnordered<BoxFuture<'static, Completion>>,
}
impl Active {
    fn attach(&mut self, id: &str, attempt: String, work: Work) {
        self.nodes.insert(id.into());
        let id = id.to_owned();
        let mut running = Running(beeftv_tasks::diagnostics::child(work));
        self.jobs.push(
            async move {
                Completion {
                    id,
                    attempt,
                    result: (&mut running.0)
                        .await
                        .unwrap_or_else(|_| Err("工作流步骤意外中断，请核对原任务".into())),
                }
            }
            .boxed(),
        );
    }
}

pub(super) fn start(state: AppState, id: String) {
    let gate = events::gate(&state, &id);
    gate.command.notify_one();
    // 结束与命令可能同时发生。至多保留一个待接管的调度器，避免丢失唤醒。
    if gate.queued.swap(true, Ordering::AcqRel) {
        return;
    }
    beeftv_tasks::diagnostics::child(async move {
        let _lock = gate.serial.lock().await;
        gate.queued.store(false, Ordering::Release);
        if let Err(error) = Box::pin(drive(&state, &id, &gate)).await {
            tracing::warn!(run_id=%id,%error,"工作流调度中断，已保存原任务回执");
        }
    });
}

async fn read(state: &AppState, id: &str) -> Result<Option<CanvasWorkflowRunRow>, String> {
    repo::get_workflow_run(state.db.pool(), &state.workspace_id, id)
        .await
        .map_err(|_| "无法读取工作流运行记录".into())
}

fn step<'a>(run: &'a Map<String, Value>, id: &str) -> Option<&'a Value> {
    run["steps"].as_array()?.iter().find(|s| s["nodeId"] == id)
}

async fn observe(
    state: AppState,
    mut notices: broadcast::Receiver<String>,
    kind: String,
    mut task: TaskRow,
) -> Output {
    loop {
        match task.status.as_str() {
            "succeeded" => return outputs::task_output(&state, &kind, &task).await,
            "failed" | "cancelled" => {
                return Err(if task.error.trim().is_empty() {
                    "任务已失败或取消".into()
                } else {
                    task.error
                });
            }
            "running" | "queued" | "held" => {}
            _ => return Err("原任务状态不可用，请核对任务记录".into()),
        }
        // 在入队/读取回执之前就订阅。消息不作完成凭证，丢消息或超时时也只读原任务。
        let _ = tokio::time::timeout(POLL_INTERVAL, async {
            while let Ok(id) = notices.recv().await {
                if id == task.id {
                    break;
                }
            }
        })
        .await;
        task = repo::get_task(state.db.pool(), &state.workspace_id, &task.id)
            .await
            .map_err(|_| "无法读取原任务")?
            .ok_or("原任务记录缺失，已停止重新提交")?;
    }
}

struct Graph {
    definition: Value,
    ordered: Vec<Value>,
    edges: Vec<Value>,
}

impl Graph {
    fn parse(row: &CanvasWorkflowRunRow) -> Result<Self, String> {
        let definition: Value =
            serde_json::from_str(&row.definition_json).map_err(|_| "无法读取工作流定义")?;
        let ordered = topo_order(&definition)?;
        let mut edges = definition["edges"].as_array().cloned().unwrap_or_default();
        edges.sort_by_key(|e| e["order"].as_u64().unwrap_or(0));
        Ok(Self {
            definition,
            ordered,
            edges,
        })
    }

    fn incoming<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        self.edges
            .iter()
            .filter(move |e| e["toNodeId"] == id)
            .filter_map(|e| e["fromNodeId"].as_str())
    }

    fn block_dependents(&self, run: &mut Map<String, Value>) {
        let mut failed = HashSet::new();
        for node in &self.ordered {
            let Some(id) = node["id"].as_str() else {
                continue;
            };
            let Some(current) = step(run, id) else {
                continue;
            };
            if matches!(
                current["status"].as_str(),
                Some("failed" | "blocked" | "cancelled")
            ) {
                failed.insert(id);
            } else if current["status"] == "pending"
                && self.incoming(id).any(|key| failed.contains(key))
            {
                failed.insert(id);
                update_step_field(
                    run,
                    id,
                    Map::from_iter([
                        ("status".to_string(), json!("blocked")),
                        ("error".to_string(), json!("等待上游步骤重试")),
                    ]),
                );
            }
        }
    }

    fn apply(&self, run: &mut Map<String, Value>, id: &str, result: Output) {
        let mut patch = Map::new();
        let selected = self
            .ordered
            .iter()
            .any(|node| node["id"] == id && node["operationId"] == "image.select");
        let result = result.and_then(|out| {
            let many = out["candidates"]
                .as_array()
                .is_some_and(|values| values.len() > 1);
            if many
                && !selected
                && self
                    .edges
                    .iter()
                    .filter(|edge| edge["fromNodeId"] == id)
                    .any(|edge| {
                        !self.ordered.iter().any(|to| {
                            to["id"] == edge["toNodeId"] && to["operationId"] == "image.select"
                        })
                    })
            {
                return Err("多张生成图片请先连接「选择图片结果」".into());
            }
            for key in ["resourceId", "text", "taskId", "candidates", "outputIndex"] {
                if let Some(v) = out.get(key) {
                    patch.insert(key.into(), v.clone());
                }
            }
            if selected && many {
                patch.insert("status".into(), json!("waiting_selection"));
            } else {
                patch.insert("status".into(), json!("succeeded"));
                patch.insert("output".into(), out);
            }
            Ok(())
        });
        if let Err(message) = result {
            run.entry("error").or_insert_with(|| json!(message));
            patch.insert("error".into(), json!(message));
            patch.insert("status".into(), json!("failed"));
        }
        let failed = patch["status"] == "failed";
        update_step_field(run, id, patch);
        if failed && !self.edges.is_empty() {
            self.block_dependents(run);
        }
        project_outputs(&self.definition, run);
    }

    async fn complete(&self, s: &AppState, run_id: &str, done: Completion) -> Result<(), String> {
        let result = match done.result {
            Ok(StepProduct::Ready(value)) => Ok(value),
            Err(error) => Err(error),
            Ok(StepProduct::Rendered(staged, _permit)) => match staged.finish().await {
                Ok((value, input)) => {
                    // 已离开可取消的作业。文件发布后，必须完成数据库提交或安全回收。
                    let saved = self
                        .merge(s, run_id, &done.id, &done.attempt, &Ok(value), Some(&input))
                        .await;
                    if !matches!(saved, Ok(true)) {
                        workflow_video::discard(s, &input).await;
                    }
                    match saved {
                        Ok(_) => return Ok(()),
                        Err(message) => Err(message),
                    }
                }
                Err(message) => Err(message),
            },
        };
        self.merge(s, run_id, &done.id, &done.attempt, &result, None)
            .await
            .map(|_| ())
    }

    async fn merge(
        &self,
        s: &AppState,
        run_id: &str,
        id: &str,
        attempt: &str,
        result: &Output,
        upload: Option<&repo::CreateResourceInput>,
    ) -> Result<bool, String> {
        // 用户可能在另一个分支选图或暂停。发生 CAS 冲突时仅把本步骤结果合并到新版本。
        while let Some(mut row) = read(s, run_id).await? {
            if !matches!(row.status.as_str(), "running" | "paused") {
                return Ok(false);
            }
            let mut run = parse_run_state(&row.state_json);
            if !step(&run, id)
                .is_some_and(|v| v["status"] == "running" && v["attemptId"] == attempt)
            {
                return Ok(false);
            }
            self.apply(&mut run, id, result.clone());
            if let Some(file) = upload {
                let next = Value::Object(run);
                let Some(resource) = workflow_runs::publish_local(
                    s.db.pool(),
                    &mut row,
                    next,
                    file.clone(),
                    s.security.require_auth,
                )
                .await
                .map_err(|e| match e {
                    DbError::UploadQuota(message) => message,
                    _ => "保存工作流处理结果失败，请检查存储服务".to_owned(),
                })?
                else {
                    continue;
                };
                events::announce(s, run_id);
                beeftv_tasks::delivery::preview::schedule(&s.db, &s.storage, &resource);
            } else {
                let phase = row.status.clone();
                if !save_state(s, &mut row, &phase, run).await? {
                    continue;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    async fn launch(
        &self,
        s: &AppState,
        row: &mut CanvasWorkflowRunRow,
        active: &mut Active,
        node: &Value,
        inputs: StepInputs,
        mut run: Map<String, Value>,
    ) -> Result<(), String> {
        let id = node["id"].as_str().ok_or("缺少步骤编号")?;
        let kind = node["mediaType"].as_str().ok_or("缺少输出类型")?;
        let phase = row.status.clone();
        let result = match node["operationId"].as_str().unwrap_or_default() {
            "generate.image" | "generate.video" | "generate.audio" | "generate.text"
            | "image.describe" | "image.ai-upscale" | "video.ai-upscale" => {
                let notices = s.worker.subscribe_completions();
                match admit(s, row, &run, node, kind, inputs).await {
                    Ok(workflow_runs::AdmittedStep { task, attempt_id }) => {
                        active.attach(
                            id,
                            attempt_id,
                            observe(s.clone(), notices, kind.to_string(), task)
                                .map(|result| result.map(StepProduct::Ready))
                                .boxed(),
                        );
                        return Ok(());
                    }
                    Err(error) => {
                        if step(&run, id)
                            .is_some_and(|v| v["status"] == "running" && !v["taskId"].is_string())
                        {
                            // 旧运行可能在收到回执前中断。不允许重试把未知的在途请求当新单。
                            update_step_field(
                                &mut run,
                                id,
                                Map::from_iter([("requiresReceipt".into(), json!(true))]),
                            );
                        }
                        Err(error)
                    }
                }
            }
            "image.select" => outputs::choices(s, id, &self.edges, &inputs.values).await,
            "video.trim" | "video.merge" | "image.crop" | "image.resize" | "video.crop"
            | "video.frame" | "video.audio" => {
                let attempt = Uuid::new_v4().to_string();
                update_step_field(
                    &mut run,
                    id,
                    Map::from_iter([
                        ("status".into(), json!("running")),
                        ("attemptId".into(), json!(attempt)),
                    ]),
                );
                if !save_state(s, row, &phase, run).await? {
                    return Ok(());
                }
                let state = s.clone();
                let saved = row.clone();
                let sources = if node["operationId"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("image.")
                {
                    inputs.ref_images
                } else {
                    inputs.ref_videos
                };
                let node = node.clone();
                let job =
                    async move { workflow_video::execute(&state, &saved, &node, &sources).await };
                active.attach(id, attempt, job.boxed());
                return Ok(());
            }
            op => Err(format!("不支持的工作流操作: {op}")),
        };
        self.apply(&mut run, id, result);
        save_state(s, row, &phase, run).await?;
        Ok(())
    }
}

async fn drive(s: &AppState, id: &str, gate: &events::Gate) -> Result<(), String> {
    let Some(mut first) = read(s, id).await? else {
        return Ok(());
    };
    if !matches!(first.status.as_str(), "queued" | "running" | "paused") {
        return Ok(());
    }
    let graph = match Graph::parse(&first) {
        Ok(v) => v,
        Err(message) => {
            let mut state = parse_run_state(&first.state_json);
            state.insert("error".into(), json!(message));
            save_state(s, &mut first, "failed", state).await?;
            return Ok(());
        }
    };
    let limit = s.worker.active_task_limit();
    let mut active = Active::default();
    while let Some(mut row) = read(s, id).await? {
        if s.worker.is_draining() || !matches!(row.status.as_str(), "queued" | "running" | "paused")
        {
            break;
        }
        let mut run = parse_run_state(&row.state_json);
        if row.status == "queued" {
            save_state(s, &mut row, "running", run).await?;
            continue;
        }
        let values = outputs::completed(&run);
        let steps: HashMap<_, _> = run["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|step| Some((step["nodeId"].as_str()?, step)))
            .collect();
        let mut ready = None;
        let mut waiting = false;
        let mut pending = false;
        let mut failed = false;
        for node in &graph.ordered {
            let key = node["id"].as_str().ok_or("缺少步骤标识")?;
            let Some(current) = steps.get(key) else {
                run.insert("error".into(), json!("工作流步骤记录缺失，已停止执行"));
                save_state(s, &mut row, "failed", run).await?;
                return Ok(());
            };
            match current["status"].as_str() {
                Some("succeeded") => {}
                Some("waiting_selection") => waiting = true,
                Some("failed" | "blocked" | "cancelled") => failed = true,
                Some("running") if active.nodes.contains(key) => {}
                Some("running") if row.status == "paused" && !current["taskId"].is_string() => {
                    pending = true
                }
                Some("running") => {
                    // 已受理任务优先恢复观察，不受重启后名额缩减影响。
                    ready = Some(node);
                    break;
                }
                Some("pending") => {
                    pending = true;
                    if ready.is_none()
                        && row.status == "running"
                        && active.nodes.len() < limit
                        && graph
                            .incoming(key)
                            .all(|upstream| values.contains_key(upstream))
                    {
                        ready = Some(node);
                    }
                }
                _ => return Err("工作流步骤状态损坏".into()),
            }
        }
        if let Some(node) = ready {
            let inputs = collect_step_inputs(node, &graph.edges, &values);
            graph
                .launch(s, &mut row, &mut active, node, inputs, run)
                .await?;
            continue;
        }
        if !active.nodes.is_empty() {
            tokio::select! {
                Some(done)=active.jobs.next()=>{
                    active.nodes.remove(&done.id);
                    graph.complete(s,id,done).await?;
                }
                _=gate.command.notified()=>{}
                _=tokio::time::sleep(POLL_INTERVAL)=>{}
            }
            continue;
        }
        if waiting || pending && row.status == "paused" {
            break;
        }
        let phase = if !failed && project_outputs(&graph.definition, &mut run) {
            run.remove("error");
            "succeeded"
        } else {
            run.entry("error")
                .or_insert_with(|| json!("缺少上游工作流输入，已停止执行"));
            "failed"
        };
        if save_state(s, &mut row, phase, run).await? {
            break;
        }
    }
    Ok(())
}
