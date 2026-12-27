//! 只接收普通画布已确认的生成参数。团队报价与结算继续由 /team 负责。
use super::*;
use beeftv_db::repo::task_batches::{self as batches, Batch, Entry, Link};
use std::collections::{HashMap, HashSet};
mod cursors;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchItem {
    item_id: String,
    node_id: String,
    task: CreateTaskRequest,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Admission {
    project_id: String,
    source_node_id: String,
    concurrency: i64,
    items: Vec<BatchItem>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    batch: Batch,
    tasks: Vec<TaskView>,
}
fn identity(value: &str) -> bool {
    !value.trim().is_empty()
        && value.trim() == value
        && value.len() <= 256
        && !value.chars().any(char::is_control)
}
async fn prepare(state: &AppState, project: &str, item: BatchItem) -> Result<Entry, ApiError> {
    let invalid = || AppError::bad_request("普通画布批次缺少唯一操作号或目标节点");
    if !identity(&item.item_id)
        || !identity(&item.node_id)
        || item.task.project_id != project
        || !matches!(
            item.task.task_type.as_str(),
            "canvas_image" | "canvas_video"
        )
        || item.task.input_json.is_some()
    {
        return Err(invalid().into());
    }
    let input = item.task.input.as_ref().ok_or_else(invalid)?;
    let metadata = &input["metadata"];
    let target_id = metadata["nodeId"]
        .as_str()
        .filter(|v| identity(v))
        .ok_or_else(invalid)?
        .to_owned();
    if item.task.task_type.strip_prefix("canvas_") != input["mode"].as_str()
        || metadata["sourceNodeId"] != item.node_id
        || metadata.get("retryOf").is_some()
    {
        return Err(invalid().into());
    }
    let outputs = match metadata.get("outputNodeIds") {
        None => vec![target_id.clone()],
        Some(Value::Array(rows)) if !rows.is_empty() && rows[0] == target_id => rows
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| identity(s))
                    .map(str::to_owned)
                    .ok_or_else(invalid)
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(invalid().into()),
    };
    let plan = prepare_task(state, None, item.task, true).await?;
    if plan.fingerprint.is_empty() || !plan.bindings.is_empty() || plan.retry_parent.is_some() {
        return Err(invalid().into());
    }
    Ok(Entry {
        item_id: item.item_id,
        node_id: item.node_id,
        target_id,
        outputs,
        input: plan.input,
        fingerprint: plan.fingerprint,
    })
}

async fn admit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    external: Option<axum::Extension<crate::routes_operations::BusinessWrite>>,
    Json(body): Json<Admission>,
) -> ApiResult<Receipt> {
    if external.is_some()
        || !identity(&id)
        || !identity(&body.project_id)
        || !identity(&body.source_node_id)
        || !(1..=256).contains(&body.items.len())
        || !(1..=10).contains(&body.concurrency)
    {
        return Err(AppError::bad_request("普通画布批次不完整或超出限制").into());
    }
    let mut entries = Vec::with_capacity(body.items.len());
    // 上游引用、配置与凭证在持有写锁之前核验，保留原引用替换对话框需要的错误详情。
    for (index, item) in body.items.into_iter().enumerate() {
        let entry = prepare(&state, &body.project_id, item)
            .await
            .map_err(|mut e| {
                e.0.details
                    .get_or_insert_with(Default::default)
                    .insert("batchItemIndex".to_owned(), json!(index));
                e
            })?;
        entries.push(entry);
    }
    let (batch, tasks) = batches::admit(
        state.db.pool(),
        &state.workspace_id,
        &id,
        &body.project_id,
        &body.source_node_id,
        body.concurrency,
        entries,
    )
    .await?;
    state.worker.notify();
    Ok(ok(Receipt {
        batch,
        tasks: tasks.into_iter().map(view).collect(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Observe {
    project_id: String,
    #[serde(default)]
    revision: i64,
    #[serde(default)]
    known: HashMap<String, String>,
    cursor: Option<String>,
    #[serde(default)]
    wait_ms: u64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Changes {
    batch: Batch,
    links: Vec<Link>,
    tasks: Vec<TaskView>,
    total: usize,
    more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
    cursor_reset: bool,
}

async fn changes(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Observe>,
) -> ApiResult<Changes> {
    if !identity(&id)
        || !identity(&body.project_id)
        || body.known.len() > 10000
        || body
            .cursor
            .as_ref()
            .is_some_and(|key| !identity(key) || !body.known.is_empty())
    {
        return Err(AppError::bad_request("批次游标无效").into());
    }
    let cached = body
        .cursor
        .as_deref()
        .and_then(|key| cursors::read(&state, &id, &body.project_id, key));
    let cursor_reset = body.cursor.is_some() && cached.is_none();
    let known = cached.as_deref().unwrap_or(&body.known);
    let mut events = state.worker.subscribe_completions();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(body.wait_ms.min(15000));
    let mut can_wait = !cursor_reset && body.wait_ms > 0;
    loop {
        let (batch, links, tasks) = batches::changes(
            state.db.pool(),
            &state.workspace_id,
            &id,
            &body.project_id,
            known,
        )
        .await?;
        if !can_wait
            || !tasks.is_empty()
            || body.revision != batch.revision
            || known.len() != links.len()
        {
            let total = links.len();
            let changed = links
                .iter()
                .filter(|link| known.get(&link.task_id) != Some(&link.updated_at))
                .count();
            // A full version vector is valid only after the last page has been sent.
            let more = changed > tasks.len();
            let cursor = if more {
                None
            } else {
                cursors::remember(&state, &id, &body.project_id, &links)
            };
            let delivered: HashSet<_> = tasks.iter().map(|row| row.id.as_str()).collect();
            let links = links
                .into_iter()
                .filter(|link| delivered.contains(link.task_id.as_str()))
                .collect();
            return Ok(ok(Changes {
                batch,
                links,
                total,
                more,
                cursor,
                cursor_reset,
                tasks: tasks.into_iter().map(view).collect(),
            }));
        }
        let ids: HashSet<_> = links.into_iter().map(|row| row.task_id).collect();
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Ok(task)) if !ids.contains(&task) => continue,
                _ => break,
            }
        }
        can_wait = false;
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Control {
    project_id: String,
    revision: i64,
    action: String,
    #[serde(default)]
    failed: HashMap<String, String>,
}
async fn control(
    State(state): State<AppState>,
    Path(id): Path<String>,
    external: Option<axum::Extension<crate::routes_operations::BusinessWrite>>,
    Json(body): Json<Control>,
) -> ApiResult<Batch> {
    if external.is_some() || !identity(&id) || !identity(&body.project_id) || body.revision < 1 {
        return Err(AppError::bad_request("批次状态版本无效").into());
    }
    let batch = batches::control(
        state.db.pool(),
        &state.workspace_id,
        &id,
        &body.project_id,
        body.revision,
        &body.action,
        &body.failed,
    )
    .await?;
    state.worker.notify();
    Ok(ok(batch))
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/task-batches/{id}", post(admit))
        .route("/task-batches/{id}/changes", post(changes))
        .route("/task-batches/{id}/control", post(control))
}
