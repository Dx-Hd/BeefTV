//! 任务受理、回执与手动恢复。队列项和目标绑定共用一次提交。

use super::{CreateTaskBindingInput, TASK_SELECT, now_rfc3339};
use crate::{DbError, models::TaskRow};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CreateTaskInput {
    pub project_id: String,
    pub client_operation_id: Option<String>,
    pub task_type: String,
    pub prompt: String,
    pub operation: String,
    pub provider: String,
    pub model: String,
    pub input_json: String,
}

pub(super) async fn lookup(
    conn: &mut SqliteConnection,
    user_id: &str,
    key: &str,
) -> Result<Option<TaskRow>, DbError> {
    // 早期提交只把操作号保存在 metadata。旧库同号多条时不能替用户选择其中一份。
    let sql = format!(
        "{TASK_SELECT} WHERE user_id=?1 AND client_operation_id=?2 \
         UNION ALL {TASK_SELECT} WHERE user_id=?1 AND COALESCE(client_operation_id,'')='' \
         AND CASE WHEN json_valid(input_json) THEN json_extract(input_json,'$.metadata.clientOperationId') END=?2 \
         LIMIT 2"
    );
    let mut rows = sqlx::query_as::<_, TaskRow>(&sql)
        .bind(user_id)
        .bind(key)
        .fetch_all(conn)
        .await?;
    if rows.len() > 1 {
        return Err(DbError::Conflict(
            "这次提交对应多条任务，请核对任务记录".into(),
        ));
    }
    Ok(rows.pop().map(|mut row| {
        row.client_operation_id = Some(key.to_owned());
        row.with_outcome()
    }))
}

pub async fn task_by_operation(
    pool: &SqlitePool,
    user_id: &str,
    operation_id: &str,
) -> Result<Option<TaskRow>, DbError> {
    let mut conn = pool.acquire().await?;
    lookup(&mut conn, user_id, operation_id).await
}

pub async fn create_task(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateTaskInput,
) -> Result<TaskRow, DbError> {
    admit_task(pool, user_id, input, "", Vec::new(), None).await
}

pub async fn admit_task(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateTaskInput,
    fingerprint: &str,
    bindings: Vec<CreateTaskBindingInput>,
    retry_parent: Option<&TaskRow>,
) -> Result<TaskRow, DbError> {
    let client_op = input
        .client_operation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(key) = client_op.as_deref()
        && let Some(existing) = lookup(&mut tx, user_id, key).await?
    {
        let same = if !fingerprint.is_empty() {
            existing.client_operation_hash == fingerprint
        } else {
            existing.client_operation_hash.is_empty()
                && existing.task_type == input.task_type
                && existing.project_id == input.project_id
                && existing.operation == input.operation
                && existing.input_json == input.input_json
                && existing.model == input.model
                && existing.prompt == input.prompt
                && existing.provider == input.provider
        };
        if !same {
            return Err(DbError::Conflict(
                "同一生成确认已用于不同内容，没有新建任务".into(),
            ));
        }
        tx.commit().await?;
        return Ok(existing);
    }
    if let Some(parent) = retry_parent {
        let allowed = crate::migration::NATIVE_TASK;
        let unchanged: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND user_id=? AND updated_at=? \
              AND status=? AND COALESCE(input_json, '{{}}')=? AND COALESCE(error_code,'')=? AND {allowed})",
        ))
        .bind(&parent.id)
        .bind(user_id)
        .bind(&parent.updated_at)
        .bind(&parent.status)
        .bind(&parent.input_json)
        .bind(&parent.error_code)
        .fetch_one(&mut *tx)
        .await?;
        if !unchanged {
            return Err(DbError::Conflict("原任务已变化，请重新核对".into()));
        }
    }
    let batch = if let Some(parent) = retry_parent {
        super::task_batches::confirmed_replacement(&mut tx, user_id, parent, &input).await?
    } else {
        None
    };
    let row = enqueue_with_status(&mut tx, user_id, input, fingerprint, bindings, batch.is_some()).await?;
    if let Some(batch) = batch {
        batch.attach(&mut tx, &row).await?;
    }
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn enqueue_in(
    tx: &mut SqliteConnection,
    user_id: &str,
    input: CreateTaskInput,
    fingerprint: &str,
    bindings: Vec<CreateTaskBindingInput>,
) -> Result<TaskRow, DbError> {
    enqueue_with_status(tx, user_id, input, fingerprint, bindings, false).await
}

pub(super) async fn enqueue_with_status(
    tx: &mut SqliteConnection,
    user_id: &str,
    mut input: CreateTaskInput,
    fingerprint: &str,
    bindings: Vec<CreateTaskBindingInput>,
    batch_waiting: bool,
) -> Result<TaskRow, DbError> {
    let replay;
    if matches!(input.task_type.as_str(), "timeline_render" | "timeline_transcription") {
        let mut data: serde_json::Value = serde_json::from_str(&input.input_json)
            .map_err(|_| DbError::Invalid("时间线任务输入格式无效".into()))?;
        replay = TaskRow::is_replay(&data);
        if input.task_type == "timeline_render" {
            crate::repo_timeline::prepare_in(tx, user_id, &input.project_id, &mut data).await?;
            input.input_json = data.to_string();
        } else {
            let source = serde_json::json!({"resourceId":data["resourceId"],"kind":"audio"});
            crate::repo_timeline::validate_in(tx, user_id, &input.project_id, &[source]).await?;
        }
    } else if !input.task_type.starts_with("team_") && !input.input_json.trim().is_empty() {
        let data: serde_json::Value = serde_json::from_str(&input.input_json)
            .map_err(|_| DbError::Invalid("任务输入格式无效".into()))?;
        replay = TaskRow::is_replay(&data);
        crate::repo_project_context::prepare(
            tx, user_id, &input.project_id, &input.task_type, &data, &mut input.prompt,
        ).await?;
        crate::repo_project_workflows::validate_task(tx, user_id, &input.project_id, &data).await?;
        crate::repo_project_assets::validate_turnaround(
            tx, user_id, &input.project_id, &data, &input.task_type,
        ).await?;
    } else {
        replay = TaskRow::manual_replay(&input.input_json);
    }
    let client_op = input
        .client_operation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let now = now_rfc3339();
    if replay
        && !matches!(
            input.task_type.as_str(),
            "text" | "canvas_text" | "text_replay"
        )
    {
        return Err(DbError::Conflict("只有文本任务支持回放".into()));
    }
    let status = if replay { "text_replay" } else if batch_waiting { "held" } else { "queued" };
    let ids = crate::correlation::Ids::current();
    let row = TaskRow {
        id: Uuid::new_v4().to_string(),
        request_id: ids.request,
        trace_id: ids.trace,
        user_id: user_id.to_string(),
        project_id: input.project_id,
        client_operation_id: client_op,
        client_operation_hash: fingerprint.to_string(),
        task_type: input.task_type,
        status: status.to_string(),
        stage: if batch_waiting { "batch_waiting".to_owned() } else { status.to_string() },
        progress: 0,
        prompt: input.prompt,
        operation: input.operation,
        provider: input.provider,
        model: input.model,
        provider_request_id: String::new(),
        provider_cancel_status: String::new(),
        provider_cancel_error: String::new(),
        provider_cancel_attempts: 0,
        provider_cancel_requested_at: None,
        provider_cancelled_at: None,
        input_json: if input.input_json.trim().is_empty() {
            "{}".to_string()
        } else {
            input.input_json
        },
        result_json: String::new(),
        text_draft: String::new(),
        error: String::new(),
        error_code: String::new(),
        attempts: 0,
        started_at: None,
        completed_at: None,
        created_at: now.clone(),
        updated_at: now,
        outcome: None,
    };

    // Go 建库的 route_run 没有默认值，首轮任务与同事务的预留流水必须同为 0。
    sqlx::query(
        "INSERT INTO tasks \
         (id, user_id, project_id, client_operation_id, client_operation_hash, type, status, stage, progress, prompt, \
          operation, provider, model, provider_request_id, input_json, result_json, text_draft, \
          error, error_code, attempts, started_at, completed_at, created_at, updated_at, route_run, request_id, trace_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.project_id)
    .bind(&row.client_operation_id)
    .bind(&row.client_operation_hash)
    .bind(&row.task_type)
    .bind(&row.status)
    .bind(&row.stage)
    .bind(row.progress)
    .bind(&row.prompt)
    .bind(&row.operation)
    .bind(&row.provider)
    .bind(&row.model)
    .bind(&row.provider_request_id)
    .bind(&row.input_json)
    .bind(&row.result_json)
    .bind(&row.text_draft)
    .bind(&row.error)
    .bind(&row.error_code)
    .bind(row.attempts)
    .bind(&row.started_at)
    .bind(&row.completed_at)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .bind(&row.request_id)
    .bind(&row.trace_id)
    .execute(&mut *tx)
    .await?;

    for mut binding in bindings {
        binding.task_id = row.id.clone();
        crate::repo_bindings::insert_task_binding(tx, user_id, binding).await?;
    }
    Ok(row.with_outcome())
}

pub async fn requeue_task(
    pool: &SqlitePool,
    user_id: &str,
    task: &TaskRow,
    recover: bool,
) -> Result<TaskRow, DbError> {
    requeue_confirmed(pool,user_id,task,recover,None).await
}

pub async fn requeue_confirmed(
    pool: &SqlitePool,
    user_id: &str,
    task: &TaskRow,
    recover: bool,
    expected_updated_at: Option<&str>,
) -> Result<TaskRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let batch = !recover && super::task_batches::check_single_retry(
        &mut tx, user_id, task, expected_updated_at,
    ).await?;
    let row = requeue_in(&mut tx, user_id, task, recover).await?;
    let row = if batch {
        super::task_batches::hold_retry(&mut tx, row).await?
    } else { row };
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn requeue_in(
    tx: &mut SqliteConnection,
    user_id: &str,
    task: &TaskRow,
    recover: bool,
) -> Result<TaskRow, DbError> {
    let (outcome, action) = task.disposition();
    let (stage, code) = if recover {
        let plan = action
            .ok_or_else(|| DbError::Conflict("缺少可安全取回的原任务回执，未重新提交".into()))?;
        ("retry_delivery", plan.error_code())
    } else if outcome.phase == "failed" && outcome.regenerate == "allowed" {
        ("queued", "RETRY_AUTHORIZED")
    } else {
        return Err(DbError::Conflict(
            "原任务不能直接重试，请先核对原结果和费用".into(),
        ));
    };
    let now = now_rfc3339();
    let allowed = crate::migration::NATIVE_TASK;
    let ids = crate::correlation::Ids::current();
    let updated = sqlx::query(&format!(
        "UPDATE tasks SET status = 'queued', stage = ?, error = '', error_code = ?, progress = 0, \
         started_at = NULL, completed_at = NULL, updated_at = ?, request_id=?, trace_id=coalesce(nullif(trace_id,''),?) WHERE id = ? AND user_id = ? \
         AND status = ? AND updated_at = ? AND COALESCE(error_code,'') = ? \
         AND COALESCE(provider_request_id,'') = ? AND COALESCE(result_json,'') = ? AND {allowed}",
    ))
    .bind(stage)
    .bind(code)
    .bind(&now)
    .bind(&ids.request)
    .bind(&ids.trace)
    .bind(&task.id)
    .bind(user_id)
    .bind(&task.status)
    .bind(&task.updated_at)
    .bind(&task.error_code)
    .bind(&task.provider_request_id)
    .bind(&task.result_json)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(DbError::Conflict("任务状态已变化，请重新查询原任务".into()));
    }
    let sql = format!("{TASK_SELECT} WHERE user_id = ? AND id = ?");
    let row = sqlx::query_as::<_, TaskRow>(&sql)
        .bind(user_id)
        .bind(&task.id)
        .fetch_one(&mut *tx)
        .await?;
    Ok(row.with_outcome())
}
