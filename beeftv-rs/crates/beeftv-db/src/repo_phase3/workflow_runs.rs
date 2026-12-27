//! Durable personal workflow steps. A task and its step receipt share one commit.
use super::{CanvasWorkflowRunRow, DbError, now_rfc3339};
use crate::{
    models::TaskRow,
    repo::{self, CreateTaskInput, TASK_SELECT},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Row, SqliteConnection, SqlitePool};

// 一次转换只编码一次。版本来自已读取的原记录，忽略外部提供的版本号。
#[derive(serde::Deserialize)]
struct RunClock {
    #[serde(default, rename = "runVersion")]
    version: u64,
}

fn encode_transition(row: &CanvasWorkflowRunRow, next: &mut Value) -> Result<String, DbError> {
    let invalid = || DbError::Invalid("工作流运行记录损坏".into());
    let clock: RunClock = serde_json::from_str(&row.state_json).map_err(|_| invalid())?;
    let map = next.as_object_mut().ok_or_else(invalid)?;
    map.insert(
        "runVersion".into(),
        json!(clock.version.checked_add(1).ok_or_else(invalid)?),
    );
    serde_json::to_string(next).map_err(|_| invalid())
}

pub async fn transition_workflow_run(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    status: &str,
    mut next: Value,
) -> Result<bool, DbError> {
    let encoded = encode_transition(row, &mut next)?;
    let mut db = pool.acquire().await?;
    transition_in(&mut db, row, status, encoded).await
}

/// 状态、版本及原始快照必须仍与本次执行一致，避免取消或重试后旧执行器回写。
async fn transition_in(
    db: &mut SqliteConnection,
    row: &mut CanvasWorkflowRunRow,
    status: &str,
    state_json: String,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let allowed = crate::migration::NATIVE_WORKFLOW;
    let changed = sqlx::query(&format!(
        "UPDATE canvas_workflow_runs SET status = ?, state_json = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND status = ? AND updated_at = ? AND state_json = ? AND {allowed}",
    ))
    .bind(status)
    .bind(&state_json)
    .bind(&now)
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.status)
    .bind(&row.updated_at)
    .bind(&row.state_json)
    .execute(db)
    .await?;
    if changed.rows_affected() == 0 {
        return Ok(false);
    }
    row.status = status.to_string();
    row.state_json = state_json;
    row.updated_at = now;
    Ok(true)
}

pub fn step_operation(run: &str, node: &str) -> String {
    format!(
        "canvas-workflow:{}",
        hex::encode(Sha256::digest(format!("{run}:{node}")))
    )
}

pub async fn active_runs(pool: &SqlitePool, user: &str) -> Result<Vec<String>, DbError> {
    // Legacy /workflows rows have the same physical table but no canvas steps.
    let allowed = crate::migration::NATIVE_WORKFLOW;
    Ok(sqlx::query_scalar(&format!(
        "SELECT id FROM canvas_workflow_runs WHERE user_id=?
       AND status IN ('queued','running','paused') AND {allowed}
       AND CASE WHEN json_valid(definition_json) THEN json_type(definition_json,'$.nodes')='array' END
       AND CASE WHEN json_valid(state_json) THEN json_type(state_json,'$.steps')='array' END
       ORDER BY created_at,id",
    ))
    .bind(user)
    .fetch_all(pool)
    .await?)
}

/// 运行记录和已提交但还没被 Worker 领取的步骤一起暂停/恢复。
/// 已领取的任务保留原单，允许其在暂停期间交付。
pub async fn set_paused(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    paused: bool,
) -> Result<bool, DbError> {
    if !(paused && matches!(row.status.as_str(), "running" | "queued")
        || !paused && row.status == "paused")
    {
        return Err(conflict());
    }
    let mut state = steps(row)?;
    let next = encode_transition(row, &mut state)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (phase, from, to) = if paused {
        ("paused", "queued", "held")
    } else {
        ("running", "held", "queued")
    };
    if !transition_in(&mut tx, row, phase, next).await? {
        return Ok(false);
    }
    for s in state["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["status"] == "running" || v["status"] == "pending")
    {
        let Some(id) = s["taskId"].as_str() else {
            continue;
        };
        let key = s["nodeId"].as_str().ok_or_else(conflict)?;
        let task = current_task(&mut tx, row, key, Some(id))
            .await?
            .ok_or_else(conflict)?;
        if task.status == from {
            let allowed = crate::migration::NATIVE_TASK;
            sqlx::query(&format!("UPDATE tasks SET status=?,updated_at=? WHERE id=? AND user_id=? AND status=? AND {allowed}"))
                .bind(to).bind(&row.updated_at).bind(id).bind(&row.user_id).bind(from).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

fn conflict() -> DbError {
    DbError::Conflict("工作流状态已变更，请重新核对".into())
}

/// 取消和移出可领取队列在同一个事务中，防止服务重启后执行已停止的步骤。
pub async fn cancel(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
) -> Result<Option<Vec<String>>, DbError> {
    if !matches!(row.status.as_str(), "queued" | "running" | "paused") {
        return Err(conflict());
    }
    let mut state = steps(row)?;
    let mut tasks = Vec::new();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for step in state["steps"].as_array_mut().ok_or_else(conflict)? {
        if !matches!(
            step["status"].as_str(),
            Some("pending" | "running" | "waiting_selection" | "blocked")
        ) {
            continue;
        }
        let key = step["nodeId"].as_str().ok_or_else(conflict)?;
        if step["status"] == "running" || step["taskId"].is_string() {
            let task = current_task(&mut tx, row, key, step["taskId"].as_str()).await?;
            if let Some(task) = task {
                repo::cancel_task_in(&mut tx, &row.user_id, &task.id).await?;
                step["taskId"] = json!(task.id);
                tasks.push(task.id);
            } else if step["status"] == "running" && !step["attemptId"].is_string() {
                step["requiresReceipt"] = json!(true);
            }
        }
        step["status"] = json!("cancelled");
    }
    let next = encode_transition(row, &mut state)?;
    if !transition_in(&mut tx, row, "cancelled", next).await? {
        return Ok(None);
    }
    tx.commit().await?;
    Ok(Some(tasks))
}

fn steps(row: &CanvasWorkflowRunRow) -> Result<Value, DbError> {
    serde_json::from_str(&row.state_json).map_err(|_| DbError::Invalid("工作流运行记录损坏".into()))
}

/// 局部渲染结果、上传配额和步骤回执同时提交。若用户操作先提交，由调度器
/// 重新读取运行状态；不能在已取消的运行下单独发布文件或占用上传额度。
pub async fn publish_local(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    mut next: Value,
    input: repo::CreateResourceInput,
    hosted: bool,
) -> Result<Option<crate::models::ResourceRow>, DbError> {
    if !matches!(row.status.as_str(), "running" | "paused") || input.provider != "local" {
        return Err(conflict());
    }
    let next = encode_transition(row, &mut next)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let phase = row.status.clone();
    if !transition_in(&mut tx, row, &phase, next).await? {
        return Ok(None);
    }
    let asset =
        crate::repo_resources::publish_upload_in(&mut tx, &row.user_id, input, None, hosted)
            .await?;
    tx.commit().await?;
    Ok(Some(asset))
}

async fn current_task(
    db: &mut SqliteConnection,
    row: &CanvasWorkflowRunRow,
    node: &str,
    task_id: Option<&str>,
) -> Result<Option<TaskRow>, DbError> {
    let stable = step_operation(&row.id, node);
    // Older Rust runs assigned an operation id at admission without recording the task id.
    // Never choose arbitrarily between multiple such attempts.
    let prefix = format!("wf:{}:{node}:", row.id);
    let native = crate::migration::NATIVE_TASK;
    // 分开查等值和旧格式的前缀范围。OR + substr 会扫描当前账号的全部历史。
    // 前缀的最后一个字符为 ':'，其下一个码位是 ';'，旧单号后缀固定为 32 位。
    let end = format!("wf:{}:{node};", row.id);
    let sql = format!(
        "SELECT tasks.*,({native}) AS native_task FROM (
         {TASK_SELECT} WHERE user_id=?1 AND client_operation_id=?2 AND (?4 IS NULL OR id=?4)
         UNION ALL
         {TASK_SELECT} WHERE user_id=?1 AND client_operation_id>=?3 AND client_operation_id<?5
         AND length(client_operation_id)=length(?3)+32 AND (?4 IS NULL OR id=?4) LIMIT 2) AS tasks"
    );
    let mut rows = sqlx::query(&sql)
        .bind(&row.user_id)
        .bind(stable)
        .bind(prefix)
        .bind(task_id)
        .bind(end)
        .fetch_all(db)
        .await?;
    if rows.len() > 1 || (rows.is_empty() && task_id.is_some()) {
        return Err(DbError::Conflict(
            "原任务回执不唯一或已缺失，已停止重新提交".into(),
        ));
    }
    let Some(record) = rows.pop() else {
        return Ok(None);
    };
    let task = TaskRow::from_row(&record)?;
    // 不能把同号但不可信的记录过滤成“没有原单”。外部任务总有请求指纹，
    // 内部工作流通过与步骤同一笔事务持久化的操作号关联，早期记录可能没有 metadata。
    let input: Value = serde_json::from_str(&task.input_json).map_err(|_| conflict())?;
    let meta = &input["metadata"];
    let kind = task
        .task_type
        .strip_prefix("canvas_")
        .ok_or_else(conflict)?;
    if !record.try_get::<bool, _>("native_task")?
        || !task.client_operation_hash.is_empty()
        || !task.project_id.is_empty()
        || !matches!(kind, "image" | "video" | "audio" | "text")
        || !input.is_object()
        || input.get("mode").is_some_and(|v| v != kind)
        || !meta.is_null() && !meta.is_object()
        || meta.get("source").is_some_and(|v| v != "canvas-workflow")
        || meta.get("nodeId").is_some_and(|v| v != node)
        || meta
            .get("clientOperationId")
            .is_some_and(|v| v.as_str() != task.client_operation_id.as_deref())
    {
        return Err(DbError::Conflict(
            "此回执不属于当前工作流步骤，已停止执行".into(),
        ));
    }
    Ok(Some(task))
}

#[derive(Debug)]
pub struct AdmittedStep {
    pub task: TaskRow,
    pub attempt_id: String,
}

/// The workflow CAS rolls back enqueue if cancellation or another executor has progressed first.
pub async fn admit(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    node: &str,
    kind: &str,
    request: Result<CreateTaskInput, String>,
) -> Result<AdmittedStep, DbError> {
    let mut next = steps(row)?;
    let step = next["steps"]
        .as_array_mut()
        .and_then(|s| s.iter_mut().find(|v| v["nodeId"] == node))
        .ok_or_else(conflict)?;
    if !(row.status == "running" || row.status == "paused" && step["status"] == "running")
        || !matches!(step["status"].as_str(), Some("pending" | "running"))
    {
        return Err(conflict());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let prior = current_task(&mut tx, row, node, step["taskId"].as_str()).await?;
    let task = match prior {
        Some(_)
            if step["status"] == "pending"
                && !step["taskId"].is_string()
                && step["requiresReceipt"] != true =>
        {
            return Err(DbError::Conflict(
                "待执行步骤已存在来源未确认的任务，请先核对".into(),
            ));
        }
        Some(task) => task,
        None if step["status"] == "running" || step["requiresReceipt"] == true => {
            return Err(DbError::Conflict(
                "原任务尚无可确认的回执，请先核对任务记录".into(),
            ));
        }
        None => {
            let mut input = request.map_err(DbError::Invalid)?;
            input.client_operation_id = Some(step_operation(&row.id, node));
            repo::enqueue_in(&mut tx, &row.user_id, input, "", Vec::new()).await?
        }
    };
    if task.task_type != format!("canvas_{kind}") || !task.project_id.is_empty() {
        return Err(DbError::Conflict("工作流任务与当前步骤不匹配".into()));
    }
    if step["taskId"] == task.id && step["status"] == "running" && step["attemptId"].is_string() {
        let attempt_id = step["attemptId"].as_str().ok_or_else(conflict)?.to_owned();
        tx.commit().await?;
        return Ok(AdmittedStep { task, attempt_id });
    }
    step["taskId"] = json!(task.id);
    step.as_object_mut()
        .ok_or_else(conflict)?
        .remove("requiresReceipt");
    step["status"] = json!("running");
    let attempt_id = uuid::Uuid::new_v4().to_string();
    step["attemptId"] = json!(attempt_id);
    let next = encode_transition(row, &mut next)?;
    let phase = row.status.clone();
    if !transition_in(&mut tx, row, &phase, next).await? {
        return Err(conflict());
    }
    tx.commit().await?;
    Ok(AdmittedStep { task, attempt_id })
}

pub async fn retry(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    mut next: Value,
) -> Result<(), DbError> {
    let previous = steps(row)?;
    let next = encode_transition(row, &mut next)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !matches!(row.status.as_str(), "failed" | "cancelled")
        || !transition_in(&mut tx, row, "queued", next).await?
    {
        return Err(conflict());
    }
    for step in previous["steps"].as_array().into_iter().flatten() {
        if !matches!(step["status"].as_str(), Some("failed" | "cancelled")) {
            continue;
        }
        let task_id = step["taskId"].as_str();
        if task_id.is_none() && step["requiresReceipt"] != true {
            continue;
        }
        let node = step["nodeId"].as_str().ok_or_else(conflict)?;
        let task = current_task(&mut tx, row, node, task_id)
            .await?
            .ok_or_else(|| DbError::Conflict("原任务尚无可确认的回执，请先核对任务记录".into()))?;
        if matches!(task.status.as_str(), "queued" | "running" | "succeeded") {
            continue;
        }
        let recover = task.disposition().1.is_some();
        repo::requeue_in(&mut tx, &row.user_id, &task, recover).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Check readiness while holding the same lock that records a user's selection.
pub async fn select(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    resource: &str,
    status: &str,
    mut next: Value,
) -> Result<bool, DbError> {
    let next = encode_transition(row, &mut next)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let ready: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources
        WHERE user_id=? AND id=? AND status='ready' AND kind='image')",
    )
    .bind(&row.user_id)
    .bind(resource)
    .fetch_one(&mut *tx)
    .await?;
    if !ready {
        return Err(DbError::Invalid("所选图片不存在或尚未保存".into()));
    }
    let saved = transition_in(&mut tx, row, status, next).await?;
    tx.commit().await?;
    Ok(saved)
}

/// Read every selected run under its owner, avoiding repeated loads of the frozen recipes.
pub async fn watch_rows(
    pool: &SqlitePool,
    user: &str,
    wanted: &std::collections::HashMap<String, u64>,
) -> Result<Vec<CanvasWorkflowRunRow>, DbError> {
    let allowed = crate::migration::NATIVE_WORKFLOW;
    let rows=sqlx::query_as::<_,CanvasWorkflowRunRow>(&format!(
        "SELECT id,user_id,client_operation_id,template_id,COALESCE(template_revision,1) template_revision,
         COALESCE(template_name,'') template_name, '' definition_json, COALESCE(state_json,'{{}}') state_json,
         status,CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at
         FROM canvas_workflow_runs WHERE user_id=? AND id IN (SELECT key FROM json_each(?)) AND {allowed}"
    )).bind(user).bind(json!(wanted).to_string()).fetch_all(pool).await?;
    if rows.len() != wanted.len() {
        return Err(DbError::NotFound("工作流或运行记录不存在".into()));
    }
    Ok(rows)
}
