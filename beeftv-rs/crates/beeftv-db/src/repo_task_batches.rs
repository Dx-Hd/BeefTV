//! 已确认的普通画布批次。任务原件仍由 tasks 持有；等待派发不占活动名额。
use super::{TASK_SELECT, now_rfc3339, task_admission};
use crate::{DbError, models::TaskRow};
use serde::Serialize;
use serde_json::Value;
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::{HashMap, HashSet};

#[path = "repo_task_batches/controls.rs"]
mod controls;
pub use controls::*;
#[path = "repo_task_batches/retries.rs"]
mod retries;
pub(super) use retries::*;

type Result<T> = std::result::Result<T, DbError>;

pub(crate) async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for ddl in [
        "CREATE TABLE IF NOT EXISTS rs_canvas_batches(
             user_id TEXT NOT NULL, id TEXT NOT NULL, project_id TEXT NOT NULL,
             source_node_id TEXT NOT NULL, concurrency INTEGER NOT NULL CHECK(concurrency BETWEEN 1 AND 10),
             state TEXT NOT NULL CHECK(state IN ('running','paused','stopped')),
             revision INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
             PRIMARY KEY(user_id,id))",
        "CREATE TABLE IF NOT EXISTS rs_canvas_batch_items(
             user_id TEXT NOT NULL,batch_id TEXT NOT NULL,item_id TEXT NOT NULL,
             node_id TEXT NOT NULL,target_id TEXT NOT NULL,task_id TEXT PRIMARY KEY,retry_of TEXT UNIQUE,
             FOREIGN KEY(user_id,batch_id) REFERENCES rs_canvas_batches(user_id,id))",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_rs_batch_target ON rs_canvas_batch_items(user_id,batch_id,target_id)
             WHERE retry_of IS NULL",
        "CREATE INDEX IF NOT EXISTS idx_rs_batch_wait ON tasks(status,created_at)
             WHERE status='held' AND stage='batch_waiting'",
        "CREATE INDEX IF NOT EXISTS idx_rs_running_tasks ON tasks(user_id,id) WHERE status='running'",
    ] {
        sqlx::query(ddl).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    pub id: String,
    pub project_id: String,
    pub source_node_id: String,
    pub concurrency: i64,
    pub state: String,
    pub revision: i64,
}

pub struct Entry {
    pub item_id: String,
    pub node_id: String,
    pub target_id: String,
    pub outputs: Vec<String>,
    pub input: super::CreateTaskInput,
    pub fingerprint: String,
}

async fn get(db: &mut SqliteConnection, user: &str, id: &str, project: &str) -> Result<Batch> {
    sqlx::query_as(
        "SELECT id,project_id,source_node_id,concurrency,state,revision FROM rs_canvas_batches
        WHERE user_id=? AND id=? AND project_id=?",
    )
    .bind(user)
    .bind(id)
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| DbError::NotFound("批次不存在".into()))
}

fn changed() -> DbError {
    DbError::Conflict("画布批次、操作号或输出目标已变化，请重新核对".into())
}

struct SavedPlan {
    revision: i64,
    targets: HashMap<String, (String, Option<String>)>,
    concurrency: Option<i64>,
    items: HashMap<String, String>,
    task_type: &'static str,
}

impl SavedPlan {
    // JSON 解包放在写事务之外。重放旧回执无需再找到已被后续编辑移除的占位节点。
    async fn read(
        pool: &SqlitePool,
        user: &str,
        id: &str,
        project: &str,
        source: &str,
    ) -> Result<Self> {
        let row = crate::repo_canvas::read_in(&mut *pool.acquire().await?, user, project)
            .await?
            .ok_or_else(|| DbError::NotFound("未找到目标画布".into()))?;
        let doc: Value = serde_json::from_str(&row.payload_json).map_err(|_| changed())?;
        let nodes = doc["nodes"].as_array().ok_or_else(changed)?;
        let batch = nodes
            .iter()
            .find(|node| node["id"] == source)
            .and_then(|n| n.pointer("/metadata/generationBatches"))
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter().find(|r| {
                    r["id"] == id
                        && r["sourceNodeId"] == source
                        && r["projectId"] == project
                        && matches!(r["status"].as_str(), Some("queued" | "running"))
                })
            });
        let mut items = HashMap::new();
        let mut task_type = "";
        if let Some(batch) = batch {
            task_type = match batch["mode"].as_str() {
                Some("storyboard_video") => "canvas_video",
                Some("batch_image" | "storyboard_image" | "action_board") => "canvas_image",
                _ => "",
            };
            for item in batch["items"].as_array().into_iter().flatten() {
                if let (Some(key), Some(node)) = (item["id"].as_str(), item["nodeId"].as_str())
                    && matches!(item["status"].as_str(), Some("waiting" | "submitting"))
                {
                    let previous = items.insert(key.to_owned(), node.to_owned());
                    if previous.is_some() {
                        return Err(changed());
                    }
                }
            }
        }
        let mut targets = HashMap::new();
        for node in nodes {
            let meta = &node["metadata"];
            if meta["taskBatchId"] == id
                && node["type"].as_str() == task_type.strip_prefix("canvas_")
                && matches!(
                    meta["generationSubmissionState"].as_str(),
                    Some("submitting" | "unknown")
                )
                && meta["taskId"].as_str().is_none_or(str::is_empty)
                && let (Some(target), Some(key)) =
                    (node["id"].as_str(), meta["taskClientOperationId"].as_str())
            {
                let source = meta["generatedFromNodeId"].as_str().map(str::to_owned);
                if targets
                    .insert(target.to_owned(), (key.to_owned(), source))
                    .is_some()
                {
                    return Err(changed());
                }
            }
        }
        Ok(Self {
            revision: row.revision,
            targets,
            concurrency: batch.and_then(|b| b["concurrency"].as_i64()),
            items,
            task_type,
        })
    }
}

pub async fn admit(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    project: &str,
    source: &str,
    concurrency: i64,
    entries: Vec<Entry>,
) -> Result<(Batch, Vec<TaskRow>)> {
    if entries.is_empty()
        || entries.len() > 256
        || !(1..=10).contains(&concurrency)
        || [user, id, project, source]
            .iter()
            .any(|s| s.trim().is_empty())
    {
        return Err(DbError::Invalid("批次目标、条数或并发数无效".into()));
    }
    let plan = SavedPlan::read(pool, user, id, project, source).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = now_rfc3339();
    sqlx::query("INSERT INTO rs_canvas_batches(user_id,id,project_id,source_node_id,concurrency,state,created_at,updated_at)
        VALUES(?,?,?,?,?,'running',?,?) ON CONFLICT(user_id,id) DO NOTHING")
        .bind(user).bind(id).bind(project).bind(source).bind(concurrency).bind(&now).bind(&now)
        .execute(&mut *tx).await?;
    let batch = get(&mut tx, user, id, project).await?;
    if batch.source_node_id != source || batch.concurrency != concurrency {
        return Err(changed());
    }
    let revision: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM canvas_projects WHERE user_id=? AND id=?")
            .bind(user)
            .bind(project)
            .fetch_optional(&mut *tx)
            .await?;
    let mut tasks = Vec::with_capacity(entries.len());
    let mut targets = HashSet::new();
    for entry in entries {
        let key = entry
            .input
            .client_operation_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(changed)?;
        if entry.input.project_id != project
            || entry.fingerprint.is_empty()
            || entry.outputs.is_empty()
            || entry.outputs.first() != Some(&entry.target_id)
            || entry
                .outputs
                .iter()
                .any(|target| !targets.insert(target.clone()))
        {
            return Err(changed());
        }
        if let Some(task) = task_admission::lookup(&mut tx, user, key).await? {
            let matched:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_canvas_batch_items
                WHERE task_id=? AND user_id=? AND batch_id=? AND item_id=? AND node_id=? AND target_id=?)")
                .bind(&task.id).bind(user).bind(id).bind(&entry.item_id).bind(&entry.node_id).bind(&entry.target_id)
                .fetch_one(&mut *tx).await?;
            if !matched || task.client_operation_hash != entry.fingerprint {
                return Err(changed());
            }
            tasks.push(task);
            continue;
        }
        if batch.state == "stopped"
            || revision != Some(plan.revision)
            || plan.task_type != entry.input.task_type
            || plan.items.get(&entry.item_id) != Some(&entry.node_id)
            || plan.concurrency != Some(concurrency)
            || entry.outputs.iter().any(|target| {
                !plan.targets.get(target).is_some_and(|(operation, owner)| {
                    operation == key
                        && (target == &entry.node_id
                            || owner.as_deref() == Some(entry.node_id.as_str()))
                })
            })
        {
            return Err(changed());
        }
        let task = task_admission::enqueue_with_status(
            &mut tx,
            user,
            entry.input,
            &entry.fingerprint,
            vec![],
            true,
        )
        .await?;
        let inserted = sqlx::query(
            "INSERT INTO rs_canvas_batch_items(user_id,batch_id,item_id,node_id,target_id,task_id)
            VALUES(?,?,?,?,?,?) ON CONFLICT(user_id,batch_id,target_id) WHERE retry_of IS NULL DO NOTHING",
        )
        .bind(user)
        .bind(id)
        .bind(&entry.item_id)
        .bind(&entry.node_id)
        .bind(&entry.target_id)
        .bind(&task.id)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(changed());
        }
        tasks.push(task);
    }
    tx.commit().await?;
    Ok((batch, tasks))
}

// 已有明确回执的取回走正常队列。这里只为从未派发或用户重新确认的等待项分配名额。
// 读取和 UPDATE 都使用同一个条件，避免暂停、停止或并发领取穿透检查。
pub(super) const ELIGIBLE: &str = "status='held' AND stage='batch_waiting'
    AND EXISTS(SELECT 1 FROM rs_canvas_batch_items i JOIN rs_canvas_batches b
        ON b.user_id=i.user_id AND b.id=i.batch_id WHERE i.task_id=tasks.id
        AND i.user_id=tasks.user_id AND b.project_id=tasks.project_id AND b.state='running'
        AND (SELECT count(*) FROM tasks r INDEXED BY idx_rs_running_tasks
            JOIN rs_canvas_batch_items j ON j.task_id=r.id
            WHERE r.user_id=b.user_id AND r.status='running'
            AND j.user_id=b.user_id AND j.batch_id=b.id)<b.concurrency)";
