use super::*;

#[derive(Debug, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub task_id: String,
    pub item_id: String,
    pub node_id: String,
    pub target_id: String,
    pub updated_at: String,
}

// 先读小字段，再批量取真正变化的任务。读事务不跨过长轮询等待。
pub async fn changes(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    project: &str,
    known: &HashMap<String, String>,
) -> Result<(Batch, Vec<Link>, Vec<TaskRow>)> {
    let mut tx = pool.begin().await?;
    let batch = get(&mut tx, user, id, project).await?;
    let links: Vec<Link> = sqlx::query_as(
        "SELECT i.task_id,i.item_id,i.node_id,i.target_id,CAST(t.updated_at AS TEXT) AS updated_at
        FROM rs_canvas_batch_items i JOIN tasks t ON t.id=i.task_id AND t.user_id=i.user_id
        WHERE i.user_id=? AND i.batch_id=? AND t.project_id=? ORDER BY i.rowid",
    )
    .bind(user)
    .bind(id)
    .bind(project)
    .fetch_all(&mut *tx)
    .await?;
    let changed_ids: Vec<_> = links
        .iter()
        .filter(|link| known.get(&link.task_id) != Some(&link.updated_at))
        .take(128)
        .map(|link| link.task_id.as_str())
        .collect();
    let rows = if changed_ids.is_empty() {
        vec![]
    } else {
        let sql = format!(
            "{TASK_SELECT} WHERE user_id=? AND project_id=? AND id IN (SELECT value FROM json_each(?))"
        );
        let ids = serde_json::to_string(&changed_ids).map_err(|_| changed())?;
        sqlx::query_as::<_, TaskRow>(&sql)
            .bind(user)
            .bind(project)
            .bind(ids)
            .fetch_all(&mut *tx)
            .await?
    };
    tx.commit().await?;
    Ok((
        batch,
        links,
        rows.into_iter().map(TaskRow::with_outcome).collect(),
    ))
}

pub async fn control(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    project: &str,
    revision: i64,
    action: &str,
    failed: &HashMap<String, String>,
) -> Result<Batch> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let batch = get(&mut tx, user, id, project).await?;
    if batch.revision != revision || batch.state == "stopped" {
        return Err(DbError::Conflict("批次状态已变化，请刷新后操作".into()));
    }
    let state = match action {
        "pause" if batch.state == "running" => "paused",
        "resume" if batch.state == "paused" => "running",
        "stop" => {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT task_id FROM rs_canvas_batch_items i
                JOIN tasks t ON t.id=i.task_id AND t.user_id=i.user_id
                WHERE i.user_id=? AND i.batch_id=? AND t.status='held' AND t.stage='batch_waiting'",
            )
            .bind(user)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
            for task in ids {
                super::super::cancel_task_in(&mut tx, user, &task).await?
            }
            "stopped"
        }
        "retry" if !failed.is_empty() && failed.len() <= 256 => {
            // 界面只提交用户确认的失败回执和时间戳，不接受客户端替换模型、提示词或凭证。
            for (task_id, updated) in failed {
                let sql = format!(
                    "{TASK_SELECT} WHERE user_id=?1 AND project_id=?2 AND id=?3 AND status='failed'
                    AND updated_at=?4 AND EXISTS(SELECT 1 FROM rs_canvas_batch_items
                    WHERE user_id=?1 AND batch_id=?5 AND task_id=?3)
                    AND NOT EXISTS(SELECT 1 FROM rs_canvas_batch_items WHERE retry_of=?3)"
                );
                let task = sqlx::query_as::<_, TaskRow>(&sql)
                    .bind(user)
                    .bind(project)
                    .bind(task_id)
                    .bind(updated)
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(changed)?;
                if !matches!(task.task_type.as_str(), "canvas_image" | "canvas_video") {
                    return Err(changed());
                }
                let row = task_admission::requeue_in(&mut tx, user, &task, false).await?;
                hold_retry(&mut tx, row).await?;
            }
            &batch.state
        }
        _ => return Err(DbError::Invalid("操作与批次状态不符".into())),
    };
    sqlx::query("UPDATE rs_canvas_batches SET state=?,revision=revision+1,updated_at=? WHERE user_id=? AND id=?")
        .bind(state).bind(now_rfc3339()).bind(user).bind(id).execute(&mut *tx).await?;
    let updated = get(&mut tx, user, id, project).await?;
    tx.commit().await?;
    Ok(updated)
}
