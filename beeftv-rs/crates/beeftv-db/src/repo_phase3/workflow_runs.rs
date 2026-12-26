//! Durable personal workflow steps. A task and its step receipt share one commit.
use super::{CanvasWorkflowRunRow, DbError, transition_in};
use crate::{
    models::TaskRow,
    repo::{self, CreateTaskInput, TASK_SELECT},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};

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
       AND status IN ('queued','running') AND {allowed}
       AND CASE WHEN json_valid(definition_json) THEN json_type(definition_json,'$.nodes')='array' END
       AND CASE WHEN json_valid(state_json) THEN json_type(state_json,'$.steps')='array' END
       ORDER BY created_at,id",
    ))
    .bind(user)
    .fetch_all(pool)
    .await?)
}

fn conflict() -> DbError {
    DbError::Conflict("工作流状态已变更，请重新核对".into())
}

fn steps(row: &CanvasWorkflowRunRow) -> Result<Value, DbError> {
    serde_json::from_str(&row.state_json).map_err(|_| DbError::Invalid("工作流运行记录损坏".into()))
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
    let sql = format!(
        "{TASK_SELECT} WHERE user_id=?1 AND
        (client_operation_id=?2 OR
        (substr(client_operation_id,1,length(?3))=?3 AND length(client_operation_id)=length(?3)+32))
        AND (?4 IS NULL OR id=?4) LIMIT 2"
    );
    let mut rows = sqlx::query_as::<_, TaskRow>(&sql)
        .bind(&row.user_id)
        .bind(stable)
        .bind(prefix)
        .bind(task_id)
        .fetch_all(db)
        .await?;
    if rows.len() > 1 || (rows.is_empty() && task_id.is_some()) {
        return Err(DbError::Conflict(
            "原任务回执不唯一或已缺失，已停止重新提交".into(),
        ));
    }
    Ok(rows.pop())
}

/// The workflow CAS rolls back enqueue if cancellation or another executor has progressed first.
pub async fn admit(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    node: &str,
    kind: &str,
    request: Result<CreateTaskInput, String>,
) -> Result<TaskRow, DbError> {
    let mut next = steps(row)?;
    let step = next["steps"]
        .as_array_mut()
        .and_then(|s| s.iter_mut().find(|v| v["nodeId"] == node))
        .ok_or_else(conflict)?;
    if row.status != "running" || !matches!(step["status"].as_str(), Some("pending" | "running")) {
        return Err(conflict());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let prior = current_task(&mut tx, row, node, step["taskId"].as_str()).await?;
    let task = match prior {
        Some(task) => task,
        None if step["status"] == "running" => {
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
    step["taskId"] = json!(task.id);
    step["status"] = json!("running");
    if !transition_in(&mut tx, row, "running", next.to_string()).await? {
        return Err(conflict());
    }
    tx.commit().await?;
    Ok(task)
}

pub async fn retry(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    next: String,
) -> Result<(), DbError> {
    let previous = steps(row)?;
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
        let Some(task_id) = step["taskId"].as_str() else {
            continue;
        };
        let node = step["nodeId"].as_str().ok_or_else(conflict)?;
        let task = current_task(&mut tx, row, node, Some(task_id))
            .await?
            .ok_or_else(conflict)?;
        if !matches!(
            task.task_type.as_str(),
            "canvas_image" | "canvas_video" | "canvas_audio" | "canvas_text"
        ) || !task.project_id.is_empty()
        {
            return Err(conflict());
        }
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
    next: String,
) -> Result<bool, DbError> {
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
