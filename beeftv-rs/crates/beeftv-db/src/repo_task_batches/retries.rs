use super::*;

#[derive(sqlx::FromRow)]
pub(crate) struct Membership {
    batch_id: String,
    item_id: String,
    node_id: String,
    target_id: String,
    task_id: String,
    state: String,
    replaced: bool,
}

async fn membership(
    db: &mut SqliteConnection,
    user: &str,
    task: &str,
) -> Result<Option<Membership>> {
    let row=sqlx::query_as::<_,Membership>("SELECT i.batch_id,i.item_id,i.node_id,i.target_id,i.task_id,b.state,
       EXISTS(SELECT 1 FROM rs_canvas_batch_items child WHERE child.retry_of=i.task_id) AS replaced
       FROM rs_canvas_batch_items i JOIN rs_canvas_batches b ON b.user_id=i.user_id AND b.id=i.batch_id
       WHERE i.user_id=? AND i.task_id=?")
       .bind(user).bind(task).fetch_optional(db).await?;
    if row.as_ref().is_some_and(|r| r.replaced) {
        return Err(DbError::Conflict(
            "原批次任务已重新生成，请查看新的回执".into(),
        ));
    }
    Ok(row)
}

pub(crate) async fn check_single_retry(
    db: &mut SqliteConnection,
    user: &str,
    task: &TaskRow,
    expected: Option<&str>,
) -> Result<bool> {
    if expected.is_some_and(|stamp| stamp != task.updated_at) {
        return Err(changed());
    }
    if let Some(info) = membership(db, user, &task.id).await? {
        if info.state != "running" || task.status != "failed" || expected.is_none() {
            return Err(DbError::Conflict("请从原批次核对状态后再重试".into()));
        }
        return Ok(true);
    }
    Ok(false)
}

pub(crate) async fn hold_retry(db: &mut SqliteConnection, mut task: TaskRow) -> Result<TaskRow> {
    sqlx::query("UPDATE tasks SET status='held',stage='batch_waiting' WHERE id=? AND user_id=?")
        .bind(&task.id)
        .bind(&task.user_id)
        .execute(db)
        .await?;
    task.status = "held".to_owned();
    task.stage = "batch_waiting".to_owned();
    Ok(task.with_outcome())
}

// 用户在单节点重新确认后可能创建新的操作号，仍须遵守原批次的状态与并发。
// 同一份失败回执只接受一个替代任务，网络重放由外层操作号先行命中。
pub(crate) async fn confirmed_replacement(
    db: &mut SqliteConnection,
    user: &str,
    parent: &TaskRow,
    input: &super::super::CreateTaskInput,
) -> Result<Option<Membership>> {
    let Some(info) = membership(db, user, &parent.id).await? else {
        return Ok(None);
    };
    let doc: Value = serde_json::from_str(&input.input_json).map_err(|_| changed())?;
    let meta = &doc["metadata"];
    if info.state != "running"
        || parent.status != "failed"
        || meta["nodeId"] != info.target_id
        || meta["retryOf"] != parent.id
        || !meta["retryOutcome"].is_object()
        || !meta["retryInputHash"].is_string()
        || input.task_type != parent.task_type
        || input.task_type.strip_prefix("canvas_") != doc["mode"].as_str()
    {
        return Err(changed());
    }
    Ok(Some(info))
}

impl Membership {
    pub(crate) async fn attach(self, db: &mut SqliteConnection, row: &TaskRow) -> Result<()> {
        sqlx::query("INSERT INTO rs_canvas_batch_items(user_id,batch_id,item_id,node_id,target_id,task_id,retry_of)
            VALUES (?,?,?,?,?,?,?)").bind(&row.user_id).bind(self.batch_id).bind(self.item_id)
            .bind(self.node_id).bind(self.target_id).bind(&row.id).bind(self.task_id).execute(db).await?;
        Ok(())
    }
}
