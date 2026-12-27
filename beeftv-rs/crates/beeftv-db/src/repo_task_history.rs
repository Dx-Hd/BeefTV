//! Go v59 任务历史与上游取消记录。旧库只补缺失的字段。

use super::{TASK_SELECT, now_rfc3339};
use crate::{
    DbError,
    models::{TaskRow, TaskTextDeltaRow},
};
use chrono::{Duration, Utc};
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

pub const MAX_DELTA_BYTES: usize = 64 * 1024;
pub const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// 外部输入仅可写入显式回放任务。序号和限额在同一个 SQLite 写事务内确认。
pub async fn append_replay_delta(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    content: String,
) -> Result<TaskTextDeltaRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let allowed = crate::migration::NATIVE_TASK;
    let owned: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND user_id=? AND status='text_replay' AND {allowed})",
    ))
    .bind(id)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if !owned {
        return Err(DbError::Conflict("任务已结束或不是手动回放任务".into()));
    }
    let (last, bytes): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(MAX(sequence),0),COALESCE(SUM(byte_count),0)
        FROM task_text_delta WHERE user_id=? AND task_id=?",
    )
    .bind(user)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let now = Utc::now();
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(byte_count),0) FROM task_text_delta WHERE user_id=? AND expires_at>?",
    )
    .bind(user)
    .bind(now.to_rfc3339())
    .fetch_one(&mut *tx)
    .await?;
    let size = content.len() as i64;
    if content.trim().is_empty()
        || content.len() > MAX_DELTA_BYTES
        || last >= 4096
        || bytes + size > MAX_TEXT_BYTES as i64
        || used + size > 64 * 1024 * 1024
    {
        return Err(DbError::Conflict("文本回放增量无效或已达到限额".into()));
    }
    let row = TaskTextDeltaRow {
        id: Uuid::new_v4().to_string(),
        user_id: user.to_string(),
        task_id: id.to_string(),
        sequence: last + 1,
        content,
        byte_count: size,
        created_at: now.to_rfc3339(),
        expires_at: (now + Duration::days(7)).to_rfc3339(),
    };
    sqlx::query("INSERT INTO task_text_delta (id,user_id,task_id,sequence,content,byte_count,created_at,expires_at)
        VALUES (?,?,?,?,?,?,?,?)").bind(&row.id).bind(user).bind(id).bind(row.sequence)
        .bind(&row.content).bind(size).bind(&row.created_at).bind(&row.expires_at).execute(&mut *tx).await?;
    sqlx::query("UPDATE tasks SET text_draft=COALESCE(text_draft,'') || ?, updated_at=? WHERE id=? AND user_id=?")
        .bind(&row.content).bind(&row.created_at).bind(id).bind(user).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn complete_text_replay(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    text: &str,
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = Utc::now();
    let result = serde_json::json!({"mode":"text","text":text}).to_string();
    let allowed = crate::migration::NATIVE_TASK;
    let update=sqlx::query(&format!("UPDATE tasks SET status='succeeded',stage='completed',progress=100,
        text_draft='',result_json=?1,completed_at=?2,updated_at=?2 WHERE id=?3 AND user_id=?4 AND status='text_replay' AND {allowed}"))
        .bind(result).bind(now.to_rfc3339()).bind(id).bind(user).execute(&mut *tx).await?;
    if update.rows_affected() != 1 {
        return Err(DbError::Conflict("该回放任务已结束或不可完成".into()));
    }
    sqlx::query("UPDATE task_text_delta SET expires_at=? WHERE user_id=? AND task_id=?")
        .bind((now + Duration::hours(24)).to_rfc3339())
        .bind(user)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn prune_task_deltas(pool: &SqlitePool) -> Result<(), DbError> {
    sqlx::query(
        "DELETE FROM task_text_delta WHERE expires_at < ? AND task_id NOT IN
        (SELECT id FROM tasks WHERE status IN ('running','queued','text_replay'))",
    )
    .bind(now_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn ensure_task_history_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('tasks')")
        .fetch_all(&mut *tx)
        .await?;
    for (column, ty) in [
        ("trace_id", "TEXT"),
        ("request_id", "TEXT"),
        ("provider_cancel_status", "TEXT"),
        ("provider_cancel_error", "TEXT"),
        ("provider_cancel_attempts", "INTEGER NOT NULL DEFAULT 0"),
        ("provider_cancel_requested_at", "TEXT"),
        ("provider_cancelled_at", "TEXT"),
        ("provider_cancel_next_check_at", "TEXT"),
    ] {
        if !columns.iter().any(|name| name == column) {
            sqlx::query(&format!("ALTER TABLE tasks ADD COLUMN {column} {ty}"))
                .execute(&mut *tx)
                .await?;
        }
    }
    for sql in [
        // 旧任务与原生任务分支互斥。保留重复操作号供受理时拒绝歧义，不改写历史输入。
        "CREATE INDEX IF NOT EXISTS idx_rs_tasks_legacy_op ON tasks(
            user_id, CASE WHEN json_valid(input_json) THEN json_extract(input_json,'$.metadata.clientOperationId') END
        ) WHERE COALESCE(client_operation_id,'')=''",
        "CREATE INDEX IF NOT EXISTS idx_rs_tasks_project_created ON tasks(user_id,project_id,created_at)",
        "CREATE INDEX IF NOT EXISTS idx_rs_tasks_active ON tasks(user_id,created_at)
            WHERE status IN ('queued','running','text_replay')",
        "CREATE INDEX IF NOT EXISTS idx_rs_tasks_project_active ON tasks(user_id,project_id,created_at)
            WHERE status IN ('queued','running','text_replay')",
        "CREATE INDEX IF NOT EXISTS idx_rs_tasks_queue ON tasks(status,created_at) WHERE status='queued'",
        "CREATE INDEX IF NOT EXISTS idx_tasks_provider_cancel ON tasks(status, provider_cancel_status, provider_cancel_next_check_at)",
        "CREATE TABLE IF NOT EXISTS task_logs (id TEXT PRIMARY KEY, user_id TEXT, task_id TEXT,
            trace_id TEXT, request_id TEXT, level TEXT, message TEXT, payload TEXT, created_at TEXT)",
        "CREATE INDEX IF NOT EXISTS idx_task_logs_task_id ON task_logs(task_id)",
        "CREATE INDEX IF NOT EXISTS idx_task_text_expires ON task_text_delta(expires_at)",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    crate::correlation::ensure(&mut tx).await?;
    // 日志和任务状态共用事务。只保存白名单阶段和归类后的错误码，不复制请求与上游错误正文。
    for (name, event) in [
        ("created", "INSERT ON tasks"),
        (
            "changed",
            "UPDATE OF stage, status, provider_cancel_status, error_code ON tasks
            WHEN OLD.status IS NOT NEW.status OR OLD.stage IS NOT NEW.stage
            OR OLD.provider_cancel_status IS NOT NEW.provider_cancel_status
            OR OLD.error_code IS NOT NEW.error_code",
        ),
    ] {
        let sql = format!("CREATE TRIGGER IF NOT EXISTS beeftv_task_{name} AFTER {event}
            BEGIN
            INSERT INTO task_logs(id,user_id,task_id,level,message,payload,created_at)
            VALUES (lower(hex(randomblob(16))),NEW.user_id,NEW.id,
                CASE WHEN NEW.status='failed' THEN 'error' WHEN NEW.status='cancelled' THEN 'warn' ELSE 'info' END,
                CASE WHEN NEW.status='cancelled' AND NEW.provider_cancel_status IN ('requested','confirmed','uncertain')
                       THEN 'cancel_' || NEW.provider_cancel_status
                     WHEN NEW.stage IN ('queued','processing','running','streaming','generating','submitted','submitting',
                        'submission_unknown','polling','finalizing','completed','failed','cancelled','retry_delivery','text_replay')
                       THEN NEW.stage ELSE 'processing' END,
                CASE WHEN NEW.error_code IN ('PROVIDER_POLL_PENDING','POLL_TIMEOUT') THEN 'provider_query_failed'
                     WHEN NEW.error_code='SUBMISSION_UNKNOWN' THEN 'provider_submission_unknown'
                     WHEN NEW.error_code='INVALID_REQUEST' THEN 'provider_reference_invalid'
                     WHEN NEW.error_code IN ('BINDING_PENDING','DELIVERY_PENDING','UPSTREAM_FAILED','UNRECOVERABLE',
                       'CONFIG_INVALID','PROVIDER_NOT_CONFIGURED','MODEL_NOT_CONFIGURED','PLUGIN_NOT_FOUND','KEY_DECRYPT_FAILED')
                       THEN NEW.error_code ELSE '' END,NEW.updated_at);
            END");
        sqlx::query(&sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLogView {
    #[serde(skip_serializing_if = "crate::correlation::hidden")]
    request_id: String,
    #[serde(skip_serializing_if = "crate::correlation::hidden")]
    trace_id: String,
    level: &'static str,
    message: &'static str,
    payload: &'static str,
    summary: &'static str,
    created_at: String,
}

pub async fn task_logs(pool: &SqlitePool, user: &str, id: &str) -> Result<Vec<TaskLogView>, DbError> {
    // 旧 Go 日志的 message/payload 可能带有地址或凭证，永远不将原文交给客户端。
    let rows: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "SELECT COALESCE(level,''),COALESCE(message,''),COALESCE(payload,''),CAST(created_at AS TEXT),
            COALESCE(request_id,''),COALESCE(trace_id,'')
         FROM task_logs WHERE user_id=? AND task_id=? ORDER BY created_at DESC,rowid DESC LIMIT 200",
    )
    .bind(user)
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(level, event, code, created_at, request_id, trace_id)| {
            let level = match level.as_str() {
                "error" => "error",
                "warn" => "warn",
                _ => "info",
            };
            let (message, summary) = match event.as_str() {
                "queued" => ("queued", "任务已入队"),
                "submitting" => ("submitting", "正在提交生成请求"),
                "submitted" => ("submitted", "上游已受理"),
                "generating" | "streaming" => ("generating", "正在生成"),
                "polling" => ("processing", "正在查询原任务"),
                "finalizing" | "retry_delivery" => ("processing", "正在取回原结果"),
                "submission_unknown" => ("submission_unknown", "未能确认上游受理状态"),
                "completed" => ("completed", "任务已完成"),
                "failed" => ("failed", "任务失败"),
                "cancelled" => ("cancelled", "本地任务已取消"),
                "cancel_requested" => ("cancelled", "已请求上游取消，等待确认"),
                "cancel_confirmed" => ("cancelled", "上游已确认取消"),
                "cancel_uncertain" => ("cancelled", "上游取消未能确认"),
                "running" | "processing" | "text_replay" => ("processing", "任务处理中"),
                _ => ("backend_event", "后台任务记录"),
            };
            let (payload, summary) = match code.as_str() {
                "provider_query_failed" => ("provider_query_failed", "上游状态查询失败，保留原任务号"),
                "provider_submission_unknown" => {
                    ("provider_submission_unknown", "未能确认原请求是否已被受理")
                }
                "provider_reference_invalid" => ("provider_reference_invalid", "请求参数无效"),
                "BINDING_PENDING" if message == "failed" => ("", "结果已保存，画布尚未完成回写"),
                "DELIVERY_PENDING" if message == "failed" => ("", "尚有生成产物未完成交付"),
                "UPSTREAM_FAILED" => ("", "上游确认生成失败"),
                "UNRECOVERABLE" => ("", "原结果已无法取回"),
                "CONFIG_INVALID"
                | "PROVIDER_NOT_CONFIGURED"
                | "MODEL_NOT_CONFIGURED"
                | "PLUGIN_NOT_FOUND"
                | "KEY_DECRYPT_FAILED" => ("", "模型渠道配置不可用"),
                _ => ("", summary),
            };
            let created_at = chrono::DateTime::parse_from_rfc3339(&created_at)
                .map(|d| d.to_rfc3339())
                .unwrap_or_default();
            TaskLogView {
                request_id,
                trace_id,
                level,
                message,
                payload,
                summary,
                created_at,
            }
        })
        .collect())
}

/// 首次领取发一次取消。网络中断或进程重启后从第二次起只查询该上游号。
pub async fn claim_provider_cancellation(pool: &SqlitePool) -> Result<Option<TaskRow>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = Utc::now();
    let allowed = crate::migration::NATIVE_TASK;
    let sql = format!(
        "{TASK_SELECT} WHERE status='cancelled' AND provider_cancel_status='requested'
        AND {allowed} AND provider_cancel_next_check_at<=? ORDER BY provider_cancel_next_check_at LIMIT 1"
    );
    let Some(mut row) = sqlx::query_as::<_, TaskRow>(&sql)
        .bind(now.to_rfc3339())
        .fetch_optional(&mut *tx)
        .await?
    else {
        tx.commit().await?;
        return Ok(None);
    };
    row.provider_cancel_attempts += 1;
    sqlx::query(
        "UPDATE tasks SET provider_cancel_attempts=?,provider_cancel_next_check_at=?
         WHERE user_id=? AND id=?",
    )
    .bind(row.provider_cancel_attempts)
    .bind((now + Duration::seconds(60)).to_rfc3339())
    .bind(&row.user_id)
    .bind(&row.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(row))
}

#[derive(Debug, Clone, Copy)]
pub enum CancellationObservation {
    Confirmed,
    Completed,
    Failed,
    Running,
    Unavailable,
    Unsupported,
}

pub async fn record_provider_cancellation(
    pool: &SqlitePool,
    row: &TaskRow,
    observed: CancellationObservation,
) -> Result<(), DbError> {
    use CancellationObservation::*;
    let now = Utc::now();
    let (status, message, recheck) = match observed {
        Confirmed => ("confirmed", "", None),
        Completed => ("uncertain", "上游在取消确认前已完成，可取回原结果", None),
        Failed => ("uncertain", "上游已失败，无法确认取消", None),
        Unsupported => ("uncertain", "当前协议未提供取消能力，无法确认上游停止", None),
        Running | Unavailable if row.provider_cancel_attempts >= 41 => {
            ("uncertain", "核对已达上限，请查询原任务", None)
        }
        Running => ("requested", "上游仍在处理，等待取消确认", Some(15)),
        Unavailable => ("requested", "暂时无法核对上游状态", Some(30)),
    };
    sqlx::query("UPDATE tasks SET provider_cancel_status=?,provider_cancel_error=?,provider_cancel_next_check_at=?,
        provider_cancelled_at=?,updated_at=? WHERE id=? AND user_id=? AND status='cancelled'
        AND provider_cancel_status='requested' AND provider_cancel_attempts=? AND provider_request_id=?")
        .bind(status).bind(message).bind(recheck.map(|s| (now+Duration::seconds(s)).to_rfc3339()))
        .bind(matches!(observed,Confirmed).then(||now.to_rfc3339())).bind(now.to_rfc3339())
        .bind(&row.id).bind(&row.user_id).bind(row.provider_cancel_attempts).bind(&row.provider_request_id)
        .execute(pool).await?;
    Ok(())
}
