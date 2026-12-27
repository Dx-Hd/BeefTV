//! 核心表 Repository 实现（Workspace / CanvasProject / Asset / Task / TaskTextDelta）。

use crate::DbError;
use crate::models::{AssetRow, CanvasProjectRow, TaskRow, TaskTextDeltaRow, WorkspaceRow};
use chrono::{Duration, Utc};
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// 获取当前本地工作区；若为空库则自动初始化默认本地工作区。
pub async fn ensure_default_workspace(pool: &SqlitePool) -> Result<WorkspaceRow, DbError> {
    if let Some(existing) = sqlx::query_as::<_, WorkspaceRow>(
        "SELECT id, name, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM workspaces ORDER BY created_at ASC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    {
        return Ok(existing);
    }

    let now = now_rfc3339();
    let row = WorkspaceRow {
        id: Uuid::new_v4().to_string(),
        name: "Local Workspace".to_string(),
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query("INSERT INTO workspaces (id, name, created_at, updated_at) VALUES (?, ?, ?, ?)")
        .bind(&row.id)
        .bind(&row.name)
        .bind(&row.created_at)
        .bind(&row.updated_at)
        .execute(pool)
        .await?;

    Ok(row)
}

pub async fn list_canvas_projects(
    pool: &SqlitePool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<CanvasProjectRow>, DbError> {
    let limit = limit.clamp(1, 500);
    let rows = sqlx::query_as::<_, CanvasProjectRow>(
        "SELECT id, user_id, COALESCE(project_id, '') AS project_id, \
         COALESCE(library_folder_id, '') AS library_folder_id, \
         COALESCE(title, '') AS title, COALESCE(payload_json, '{}') AS payload_json, \
         COALESCE(revision, 1) AS revision, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_projects WHERE user_id = ? ORDER BY updated_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_canvas_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<CanvasProjectRow>, DbError> {
    let row = sqlx::query_as::<_, CanvasProjectRow>(
        "SELECT id, user_id, COALESCE(project_id, '') AS project_id, \
         COALESCE(library_folder_id, '') AS library_folder_id, \
         COALESCE(title, '') AS title, COALESCE(payload_json, '{}') AS payload_json, \
         COALESCE(revision, 1) AS revision, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_projects WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn create_canvas_project(
    pool: &SqlitePool,
    user_id: &str,
    id: Option<String>,
    title: String,
    payload_json: String,
    project_id: String,
    library_folder_id: String,
) -> Result<CanvasProjectRow, DbError> {
    crate::repo_canvas::create(
        pool,
        CanvasProjectRow {
            id: id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            user_id: user_id.to_string(),
            project_id,
            library_folder_id,
            title,
            payload_json,
            revision: 1,
            created_at: now_rfc3339(),
            updated_at: String::new(),
        },
        false,
    )
    .await
}

pub async fn update_canvas_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    title: Option<String>,
    payload_json: Option<String>,
    expected_revision: Option<i64>,
) -> Result<Option<CanvasProjectRow>, DbError> {
    crate::repo_canvas::save(
        pool,
        user_id,
        id,
        title,
        payload_json,
        expected_revision,
        "automatic",
    )
    .await
}

pub async fn delete_canvas_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    expected_revision: Option<i64>,
) -> Result<bool, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let removed = delete_canvas_in(&mut tx, user_id, id, expected_revision).await?;
    tx.commit().await?;
    Ok(removed)
}

pub(crate) async fn delete_canvas_in(
    tx: &mut sqlx::SqliteConnection,
    user_id: &str,
    id: &str,
    expected_revision: Option<i64>,
) -> Result<bool, DbError> {
    let Some((project, actual)) = sqlx::query_as::<_, (String, i64)>(
        "SELECT coalesce(project_id,''), revision FROM canvas_projects WHERE id=? AND user_id=?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    if let Some(expected) = expected_revision
        && expected != actual
    {
        return Err(DbError::RevisionConflict { expected, actual });
    }
    if !project.is_empty() {
        crate::repo_project_context::touch(tx, user_id, &project).await?;
    }
    crate::repo_canvas::drawings::tombstone(tx, user_id, id, None).await?;
    sqlx::query("DELETE FROM canvas_snapshots WHERE canvas_id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM canvas_unit_links WHERE canvas_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let res = sqlx::query("DELETE FROM canvas_projects WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_assets(
    pool: &SqlitePool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<AssetRow>, DbError> {
    let limit = limit.clamp(1, 500);
    let rows = sqlx::query_as::<_, AssetRow>(
        "SELECT id, user_id, COALESCE(folder_id, '') AS folder_id, \
         COALESCE(kind, '') AS kind, COALESCE(category, 'other') AS category, \
         COALESCE(status, 'draft') AS status, COALESCE(primary_version_id, '') AS primary_version_id, \
         COALESCE(title, '') AS title, COALESCE(payload_json, '{}') AS payload_json, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM assets WHERE user_id = ? ORDER BY updated_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_asset(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<AssetRow>, DbError> {
    let row = sqlx::query_as::<_, AssetRow>(
        "SELECT id, user_id, COALESCE(folder_id, '') AS folder_id, \
         COALESCE(kind, '') AS kind, COALESCE(category, 'other') AS category, \
         COALESCE(status, 'draft') AS status, COALESCE(primary_version_id, '') AS primary_version_id, \
         COALESCE(title, '') AS title, COALESCE(payload_json, '{}') AS payload_json, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM assets WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn create_asset(
    pool: &SqlitePool,
    user_id: &str,
    kind: String,
    category: String,
    title: String,
    payload_json: String,
    folder_id: String,
) -> Result<AssetRow, DbError> {
    let now = now_rfc3339();
    let row = AssetRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        folder_id,
        kind,
        category: if category.trim().is_empty() {
            "other".to_string()
        } else {
            category
        },
        status: "draft".to_string(),
        primary_version_id: String::new(),
        title,
        payload_json,
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query(
        "INSERT INTO assets \
         (id, user_id, folder_id, kind, category, status, primary_version_id, title, payload_json, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.folder_id)
    .bind(&row.kind)
    .bind(&row.category)
    .bind(&row.status)
    .bind(&row.primary_version_id)
    .bind(&row.title)
    .bind(&row.payload_json)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;

    Ok(row)
}

pub async fn delete_asset(pool: &SqlitePool, user_id: &str, id: &str) -> Result<bool, DbError> {
    let res = sqlx::query("DELETE FROM assets WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

pub use crate::repo_assets::{move_assets_folder, upsert_asset};

pub(crate) const TASK_SELECT: &str = "SELECT id, user_id, COALESCE(project_id, '') AS project_id, client_operation_id, \
    COALESCE(request_id,'') AS request_id, COALESCE(trace_id,'') AS trace_id, \
    COALESCE(client_operation_hash, '') AS client_operation_hash, \
    COALESCE(type, '') AS task_type, COALESCE(status, '') AS status, \
    COALESCE(stage, '') AS stage, COALESCE(progress, 0) AS progress, \
    COALESCE(prompt, '') AS prompt, COALESCE(operation, '') AS operation, \
    COALESCE(provider, '') AS provider, COALESCE(model, '') AS model, \
    COALESCE(provider_request_id, '') AS provider_request_id, \
    COALESCE(provider_cancel_status, '') AS provider_cancel_status, \
    COALESCE(provider_cancel_error, '') AS provider_cancel_error, \
    COALESCE(provider_cancel_attempts, 0) AS provider_cancel_attempts, \
    CAST(provider_cancel_requested_at AS TEXT) AS provider_cancel_requested_at, \
    CAST(provider_cancelled_at AS TEXT) AS provider_cancelled_at, \
    COALESCE(input_json, '{}') AS input_json, COALESCE(result_json, '') AS result_json, \
    COALESCE(text_draft, '') AS text_draft, COALESCE(error, '') AS error, \
    COALESCE(error_code, '') AS error_code, COALESCE(attempts, 0) AS attempts, \
    CAST(started_at AS TEXT) AS started_at, CAST(completed_at AS TEXT) AS completed_at, \
    CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
    FROM tasks";

pub async fn list_tasks(
    pool: &SqlitePool,
    user_id: &str,
    project_id: Option<&str>,
    active_only: bool,
    limit: i64,
) -> Result<Vec<TaskRow>, DbError> {
    let limit = limit.clamp(1, 500);
    let project_id = project_id.filter(|p| !p.trim().is_empty());
    // 未运行 ANALYZE 的新库可能为了排序而扫描整份归档。活跃查询只走小型部分索引。
    let index = match (active_only, project_id) {
        (true, Some(_)) => " INDEXED BY idx_rs_tasks_project_active",
        (true, None) => " INDEXED BY idx_rs_tasks_active",
        _ => "",
    };
    let mut sql = format!("{TASK_SELECT}{index} WHERE user_id = ?");

    if project_id.is_some() {
        sql.push_str(" AND project_id = ?");
    }
    if active_only {
        sql.push_str(" AND status IN ('queued', 'running', 'text_replay')");
    }
    // 列别名是 CAST，按原始列排序才能直接走复合索引。rowid 打破同一时刻的并列。
    sql.push_str(" ORDER BY tasks.created_at DESC, tasks.rowid DESC LIMIT ?");

    let mut q = sqlx::query_as::<_, TaskRow>(&sql).bind(user_id);
    if let Some(pid) = project_id {
        q = q.bind(pid);
    }
    let rows = q.bind(limit).fetch_all(pool).await?;
    Ok(rows.into_iter().map(TaskRow::with_outcome).collect())
}

pub async fn get_task(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<TaskRow>, DbError> {
    let sql = format!("{TASK_SELECT} WHERE id = ? AND user_id = ?");
    let row = sqlx::query_as::<_, TaskRow>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(TaskRow::with_outcome))
}

#[path = "repo_task_admission.rs"]
mod task_admission;
pub use task_admission::*;
#[path = "repo_task_batches.rs"]
pub mod task_batches;
#[path = "repo_task_history.rs"]
mod task_history;
pub use task_history::*;

pub async fn cancel_task(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<TaskRow>, DbError> {
    let mut conn = pool.acquire().await?;
    cancel_task_in(&mut conn, user_id, id).await?;
    drop(conn);
    get_task(pool, user_id, id).await
}

pub(crate) async fn cancel_task_in(
    conn: &mut sqlx::SqliteConnection,
    user_id: &str,
    id: &str,
) -> Result<(), DbError> {
    let now = now_rfc3339();
    // 在同一条写入中检查最新的受理号，避免读取和取消之间恰好收到上游回执。
    let allowed = crate::migration::NATIVE_TASK;
    sqlx::query(&format!(
        "UPDATE tasks SET status='cancelled', stage='cancelled', completed_at=?1, updated_at=?1,
          provider_cancel_attempts=0, provider_cancelled_at=NULL,
          provider_cancel_requested_at=CASE WHEN status='running' OR COALESCE(provider_request_id,'')<>'' THEN ?1 END,
          provider_cancel_next_check_at=CASE WHEN COALESCE(provider_request_id,'')<>'' THEN ?1 END,
          provider_cancel_status=CASE
            WHEN COALESCE(error_code,'') IN ('BINDING_PENDING','DELIVERY_PENDING') THEN 'uncertain'
            WHEN COALESCE(provider_request_id,'')<>'' THEN 'requested'
            WHEN status='running' AND stage NOT IN ('running','queued') THEN 'uncertain' ELSE '' END,
          provider_cancel_error=CASE
            WHEN COALESCE(error_code,'') IN ('BINDING_PENDING','DELIVERY_PENDING') THEN '上游已有产物，已停止本地交付'
            WHEN COALESCE(provider_request_id,'')='' AND status='running' AND stage NOT IN ('running','queued')
              THEN '没有上游任务号，无法确认上游取消' ELSE '' END
         WHERE id=?2 AND user_id=?3 AND status IN ('queued','running','text_replay','held') AND {allowed}",
    ))
    .bind(now)
    .bind(id)
    .bind(user_id)
    .execute(conn)
    .await?;

    Ok(())
}

/// 进程中断后只允许查询已受理的原单或补交已保存的结果。无回执时无法证明未扣费。
pub async fn requeue_interrupted_tasks(pool: &SqlitePool) -> Result<u64, DbError> {
    let now = now_rfc3339();
    let mut tx = pool.begin().await?;
    let allowed = crate::migration::NATIVE_TASK;
    let res = sqlx::query(&format!(
        "UPDATE tasks SET status = 'queued', stage = 'retry_delivery', updated_at = ? \
         WHERE status = 'running' AND {allowed} AND ((type IN ('timeline_render','timeline_transcription') AND provider='local') OR \
            TRIM(COALESCE(provider_request_id, '')) <> '' OR \
            (error_code IN ('DELIVERY_PENDING','BINDING_PENDING') AND COALESCE(result_json,'') <> ''))",
    ))
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        "UPDATE tasks SET status = 'failed', stage = 'submission_unknown', \
         error = '服务重启时未取得提交回执，请核对上游记录，未自动重新生成', \
         error_code = 'SUBMISSION_UNKNOWN', completed_at = ?, updated_at = ? \
         WHERE status = 'running' AND {allowed}",
    ))
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(res.rows_affected())
}

/// 原子认领队列中最早的一条 `queued` 任务并流转为 `running`。
pub async fn claim_next_queued_task(pool: &SqlitePool) -> Result<Option<TaskRow>, DbError> {
    let allowed = crate::migration::NATIVE_TASK;
    let next = |gate: &str| {
        format!(
            "{TASK_SELECT} WHERE {gate} AND {allowed} ORDER BY tasks.created_at, tasks.rowid LIMIT 1"
        )
    };
    let normal = "status='queued'";
    let queued = sqlx::query_as::<_, TaskRow>(&next(normal))
        .fetch_optional(pool)
        .await?;
    let (mut task, gate) = match queued {
        Some(row) => (row, normal),
        None => {
            let Some(row) = sqlx::query_as::<_, TaskRow>(&next(task_batches::ELIGIBLE))
                .fetch_optional(pool)
                .await?
            else {
                return Ok(None);
            };
            (row, task_batches::ELIGIBLE)
        }
    };

    let now = now_rfc3339();
    let res = sqlx::query(&format!(
        "UPDATE tasks SET status = 'running', stage = 'running', attempts = attempts + 1, \
         started_at = COALESCE(started_at, ?), updated_at = ? \
         WHERE id = ? AND {gate} AND {allowed}",
    ))
    .bind(&now)
    .bind(&now)
    .bind(&task.id)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Ok(None);
    }

    task.status = "running".to_string();
    task.stage = "running".to_string();
    task.attempts += 1;
    if task.started_at.is_none() {
        task.started_at = Some(now.clone());
    }
    task.updated_at = now;
    Ok(Some(task.with_outcome()))
}

pub async fn update_task_progress(
    pool: &SqlitePool,
    id: &str,
    stage: &str,
    progress: i64,
    text_draft: Option<&str>,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let progress = progress.clamp(0, 100);
    let res = if let Some(draft) = text_draft {
        sqlx::query(
            "UPDATE tasks SET stage = ?, progress = ?, text_draft = ?, updated_at = ? \
             WHERE id = ? AND status = 'running'",
        )
        .bind(stage)
        .bind(progress)
        .bind(draft)
        .bind(&now)
        .bind(id)
        .execute(pool)
        .await?
    } else {
        sqlx::query(
            "UPDATE tasks SET stage = ?, progress = ?, updated_at = ? \
             WHERE id = ? AND status = 'running'",
        )
        .bind(stage)
        .bind(progress)
        .bind(&now)
        .bind(id)
        .execute(pool)
        .await?
    };
    Ok(res.rows_affected() > 0)
}

/// 保留局部结果与绑定进度，只有所有交付都成功后才允许发布完成状态。
pub async fn checkpoint_task_delivery(
    pool: &SqlitePool,
    id: &str,
    result_json: &str,
    error_code: &str,
) -> Result<bool, DbError> {
    let mut conn = pool.acquire().await?;
    checkpoint_delivery_in(&mut conn, id, None, result_json, error_code).await
}

pub(crate) async fn checkpoint_delivery_in(
    conn: &mut sqlx::SqliteConnection,
    id: &str,
    attempt: Option<(&str, i64)>,
    result_json: &str,
    error_code: &str,
) -> Result<bool, DbError> {
    let res = sqlx::query(
        "UPDATE tasks SET result_json = ?1, stage = 'finalizing', progress = 95, \
         error_code = ?2, updated_at = ?3 WHERE id = ?4 AND status = 'running' \
         AND (?5 IS NULL OR (user_id = ?5 AND attempts = ?6))",
    )
    .bind(result_json)
    .bind(error_code)
    .bind(now_rfc3339())
    .bind(id)
    .bind(attempt.map(|a| a.0))
    .bind(attempt.map(|a| a.1))
    .execute(conn)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// 持有写事务期间同时核对任务与画布，取消后不能提交迟到的结果。
pub async fn apply_task_delivery(
    pool: &SqlitePool,
    task: &TaskRow,
    canvas_id: &str,
    revision: i64,
    payload: &str,
) -> Result<bool, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tasks t JOIN canvas_projects c ON c.user_id=t.user_id
          WHERE t.id=? AND t.user_id=? AND c.id=? AND c.revision=?
            AND t.status='running' AND t.error_code='BINDING_PENDING'
            AND (coalesce(t.project_id,'')='' OR t.project_id=c.id OR t.project_id=c.project_id))",
    )
    .bind(&task.id)
    .bind(&task.user_id)
    .bind(canvas_id)
    .bind(revision)
    .fetch_one(&mut *tx)
    .await?;
    if !active {
        return Ok(false);
    }
    let changed = crate::repo_canvas::save_in(
        &mut tx,
        &task.user_id,
        canvas_id,
        None,
        Some(payload.to_owned()),
        Some(revision),
        "task.bind",
    )
    .await?;
    tx.commit().await?;
    Ok(changed.is_some())
}

pub async fn complete_task_succeeded(
    pool: &SqlitePool,
    id: &str,
    result_json: &str,
    text_draft: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let res = sqlx::query(
        "UPDATE tasks SET status = 'succeeded', stage = 'completed', progress = 100, error = '', error_code = '', \
         result_json = ?, text_draft = ?, completed_at = ?, updated_at = ? \
         WHERE id = ? AND status = 'running'",
    )
    .bind(result_json)
    .bind(text_draft)
    .bind(&now)
    .bind(&now)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(false);
    }
    crate::repo_project_assets::finalize_turnaround(&mut tx, id, result_json).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn complete_task_failed(
    pool: &SqlitePool,
    id: &str,
    error: &str,
    error_code: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE tasks SET status = 'failed', stage = 'failed', error = ?, error_code = ?, \
         completed_at = ?, updated_at = ? \
         WHERE id = ? AND status = 'running'",
    )
    .bind(error)
    .bind(error_code)
    .bind(&now)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn set_task_provider_request_id(
    pool: &SqlitePool,
    id: &str,
    provider_request_id: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE tasks SET provider_request_id = ?, updated_at = ? WHERE id = ? AND status = 'running'
        AND (COALESCE(provider_request_id,'')='' OR provider_request_id=?)",
    )
    .bind(provider_request_id)
    .bind(&now)
    .bind(id)
    .bind(provider_request_id)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 && !provider_request_id.trim().is_empty() {
        // 本地取消与上游回执并发时，保留迟到的任务号进入取消核对，不恢复正常生成。
        sqlx::query(
            "UPDATE tasks SET provider_request_id=?1,provider_cancel_status='requested',
            provider_cancel_error='',provider_cancel_attempts=0,provider_cancel_requested_at=?2,
            provider_cancel_next_check_at=?2,updated_at=?2 WHERE id=?3 AND status='cancelled'
            AND COALESCE(provider_request_id,'')='' AND provider_cancel_status='uncertain'",
        )
        .bind(provider_request_id)
        .bind(&now)
        .bind(id)
        .execute(pool)
        .await?;
    }
    Ok(res.rows_affected() > 0)
}

/// 持久化一条文本任务增量事件，用于进程重启后按递增 `sequence` 续传。
pub async fn append_task_text_delta(
    pool: &SqlitePool,
    user_id: &str,
    task_id: &str,
    sequence: i64,
    content: &str,
) -> Result<TaskTextDeltaRow, DbError> {
    let now = Utc::now();
    let expires = now + Duration::hours(24);
    let row = TaskTextDeltaRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        task_id: task_id.to_string(),
        sequence,
        content: content.to_string(),
        byte_count: content.len() as i64,
        created_at: now.to_rfc3339(),
        expires_at: expires.to_rfc3339(),
    };
    sqlx::query(
        "INSERT OR REPLACE INTO task_text_delta \
         (id, user_id, task_id, sequence, content, byte_count, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.task_id)
    .bind(row.sequence)
    .bind(&row.content)
    .bind(row.byte_count)
    .bind(&row.created_at)
    .bind(&row.expires_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn list_task_text_deltas_after(
    pool: &SqlitePool,
    user_id: &str,
    task_id: &str,
    after_sequence: i64,
) -> Result<Vec<TaskTextDeltaRow>, DbError> {
    let rows = sqlx::query_as::<_, TaskTextDeltaRow>(
        "SELECT id, user_id, task_id, sequence, COALESCE(content, '') AS content, \
         COALESCE(byte_count, 0) AS byte_count, \
         CAST(created_at AS TEXT) AS created_at, CAST(expires_at AS TEXT) AS expires_at \
         FROM task_text_delta \
         WHERE user_id = ? AND task_id = ? AND sequence > ? \
         ORDER BY sequence ASC",
    )
    .bind(user_id)
    .bind(task_id)
    .bind(after_sequence)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub use crate::repo_agent::*;
pub use crate::repo_bindings::*;
pub use crate::repo_compat::*;
pub use crate::repo_member_sessions::*;
pub use crate::repo_phase3::*;
pub use crate::repo_projects::*;
pub use crate::repo_providers::*;
pub use crate::repo_refs::*;
pub use crate::repo_resources::*;
pub use crate::repo_settings::*;
pub use crate::repo_team::*;
