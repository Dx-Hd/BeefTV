//! 团队任务列表只读同一快照。结算仍由 Worker 和原有账务路径执行。
use super::{LedgerError, Record, Result, SELECT, repo};
use crate::models::{TaskOutcome, TaskRow, TeamMemberRow};
use crate::repo_team_ai::ACTIVE_MEMBER_SQL;
use serde_json::Value;
use sqlx::{FromRow, Row, SqlitePool, sqlite::SqliteRow};
use std::collections::HashMap;

pub const MAX_TASKS: usize = 500;

pub struct Status {
    pub charge: Value,
    pub task_status: String,
    pub progress: i64,
    pub error: String,
    pub error_code: String,
    pub outcome: TaskOutcome,
    pub delivered: bool,
    target: Option<String>,
}

fn project(row: SqliteRow) -> Option<Status> {
    // 逐行提取，避免把整批任务输入、草稿和结果带到 HTTP 层。有损坏的旧记录时
    // 单项不可见，其他任务仍可查询。真正的 SQL 错误由外层传播。
    let job = Record::from_row(&row).ok()?;
    let charge = job.charge().ok()?;
    let task = TaskRow::from_row(&row).ok()?;
    if !matches!(
        charge["status"].as_str(),
        Some("reserved" | "settled" | "refunded")
    ) || charge["nodeId"].as_str().is_none_or(str::is_empty)
        || charge["id"].as_str().is_none_or(str::is_empty)
        || charge["points"].as_i64().is_none_or(|p| p < 0)
    {
        return None;
    }
    let outcome = task.disposition().0;
    Some(Status {
        charge,
        task_status: task.status,
        progress: task.progress,
        error: task.error,
        error_code: task.error_code,
        outcome,
        delivered: false,
        target: row.try_get("target").ok()?,
    })
}

fn status_query() -> String {
    format!(
        "SELECT j.*,t.*,CASE WHEN t.status='succeeded' THEN
          (SELECT CASE WHEN j.kind='text' THEN 'text' ELSE 'resource:'||r.id END
           FROM task_bindings b LEFT JOIN resources r ON r.id=b.delivered_resource_id
             AND r.user_id=b.user_id AND r.status='ready'
           WHERE b.user_id=j.team_id AND b.task_id=j.task_id AND b.canvas_project_id=j.canvas_id
             AND b.node_id=j.node_id AND b.target_type='canvas_node' AND b.status='delivered'
           LIMIT 1) END AS target
         FROM json_each(?) requested CROSS JOIN ({SELECT} AND c.canvas_id=?
            AND ((j.scene IN ('media','workflow','upscale') AND (j.member_id=? OR ?))
                OR (j.scene='text' AND j.member_id=? AND ?))
         ) j ON j.task_id=requested.value CROSS JOIN ({}) t ON t.user_id=j.team_id AND t.id=j.task_id AND t.project_id=j.canvas_id",
        repo::TASK_SELECT
    )
}

pub async fn batch(
    pool: &SqlitePool,
    member: &TeamMemberRow,
    canvas: &str,
    ids: &[&str],
) -> Result<(i64, Vec<Status>)> {
    if ids.is_empty() || ids.len() > MAX_TASKS {
        return Err(LedgerError::Invalid);
    }
    let mut tx = pool.begin().await?;
    let (revision,role):(i64,String)=sqlx::query_as(&format!(
        "SELECT COALESCE(p.revision,1),m.role FROM canvas_projects p
         JOIN dxtv_team_members m ON m.team_id=p.user_id LEFT JOIN dxtv_team_users u ON u.id=m.user_id
         WHERE p.user_id=? AND p.id=? AND m.id=? AND {ACTIVE_MEMBER_SQL}
         AND m.role IN ('owner','admin','member','editor','viewer')"
    )).bind(&member.team_id).bind(canvas).bind(&member.id).fetch_optional(&mut *tx).await?.ok_or(LedgerError::NotFound)?;
    let admin = matches!(role.as_str(), "owner" | "admin");
    // IN 子查询可能先扫团队全部历史。固定以请求 ID 为外表，用 task_id 索引关联记录。
    let rows = sqlx::query(&status_query())
        .bind(serde_json::json!(ids).to_string())
        .bind(&member.team_id)
        .bind(canvas)
        .bind(&member.id)
        .bind(admin)
        .bind(&member.id)
        .bind(role != "viewer")
        .map(project)
        .fetch_all(&mut *tx)
        .await?;
    let mut statuses: Vec<_> = rows.into_iter().flatten().collect();
    let mut ready = HashMap::new();
    for (index, status) in statuses.iter().enumerate() {
        if status.outcome.phase == "ready" {
            ready.insert(
                status.charge["taskId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                index,
            );
        }
    }
    if !ready.is_empty() {
        // 仅已产出的任务需要检查落点。扫描一次画布，不能为每个任务重复解析整张画布。
        let proof = sqlx::query(
            "SELECT n.value->>'id' node_id,n.value->>'$.metadata.taskId' task_id,
                n.value->>'$.metadata.storageKey' storage,
                n.value->>'$.metadata.teamTextResultTaskId' text_result,
                length(trim(n.value->>'$.metadata.content'))>0 has_text
             FROM canvas_projects p, json_each(p.payload_json,'$.nodes') n
             WHERE p.user_id=? AND p.id=? AND n.type='object'
             AND n.value->>'$.metadata.taskId' IN (SELECT value FROM json_each(?))",
        )
        .bind(&member.team_id)
        .bind(canvas)
        .bind(serde_json::json!(ready.keys().collect::<Vec<_>>()).to_string())
        .fetch_all(&mut *tx)
        .await?;
        for node in proof {
            let Ok(task) = node.try_get::<&str, _>("task_id") else {
                continue;
            };
            let Some(&idx) = ready.get(task) else {
                continue;
            };
            let item = &mut statuses[idx];
            if node.try_get::<&str, _>("node_id").ok() != item.charge["nodeId"].as_str() {
                continue;
            }
            item.delivered = if item.charge["kind"] == "text" {
                node.try_get::<bool, _>("has_text").unwrap_or(false)
                    && (item.target.as_deref() == Some("text")
                        || node.try_get::<&str, _>("text_result").ok() == Some(task))
            } else {
                item.target.as_deref().is_some_and(|expected| {
                    node.try_get::<&str, _>("storage").ok() == Some(expected)
                })
            };
        }
    }
    tx.commit().await?;
    Ok((revision, statuses))
}

#[tokio::test]
async fn batch_looks_up_jobs_and_charges_by_requested_task() {
    let db = crate::Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let rows = sqlx::query(&format!("EXPLAIN QUERY PLAN {}", status_query()))
        .bind("[\"task\"]")
        .bind("team")
        .bind("canvas")
        .bind("member")
        .bind(false)
        .bind("member")
        .bind(true)
        .fetch_all(db.pool())
        .await
        .unwrap();
    let plan = rows
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>();
    eprintln!("{}", plan.join("\n"));
    for table in ["j", "c"] {
        assert!(plan.iter().any(
            |step| step.starts_with(&format!("SEARCH {table} ")) && step.contains("task_id=?")
        ));
    }
}
