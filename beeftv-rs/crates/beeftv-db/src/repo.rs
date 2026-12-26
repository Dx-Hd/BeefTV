//! 核心表 Repository 实现（Workspace / CanvasProject / Asset / Task / TaskTextDelta）。

use crate::models::{AssetRow, CanvasProjectRow, TaskRow, TaskTextDeltaRow, WorkspaceRow};
use crate::DbError;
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

    sqlx::query(
        "INSERT INTO workspaces (id, name, created_at, updated_at) VALUES (?, ?, ?, ?)",
    )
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
    let now = now_rfc3339();
    let row = CanvasProjectRow {
        id: id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        user_id: user_id.to_string(),
        project_id,
        library_folder_id,
        title,
        payload_json,
        revision: 1,
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query(
        "INSERT INTO canvas_projects \
         (id, user_id, project_id, library_folder_id, title, payload_json, revision, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.project_id)
    .bind(&row.library_folder_id)
    .bind(&row.title)
    .bind(&row.payload_json)
    .bind(row.revision)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;

    Ok(row)
}

/// 原子乐观锁更新画布工程：当指定 `expected_revision` 时直接在 SQL `WHERE` 子句中校验版本，杜绝 TOCTOU 竞争。
pub async fn update_canvas_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    title: Option<String>,
    payload_json: Option<String>,
    expected_revision: Option<i64>,
) -> Result<Option<CanvasProjectRow>, DbError> {
    let now = now_rfc3339();
    if let Some(expected) = expected_revision {
        let res = sqlx::query(
            "UPDATE canvas_projects SET \
             title = COALESCE(?, title), \
             payload_json = COALESCE(?, payload_json), \
             revision = revision + 1, \
             updated_at = ? \
             WHERE id = ? AND user_id = ? AND revision = ?",
        )
        .bind(&title)
        .bind(&payload_json)
        .bind(&now)
        .bind(id)
        .bind(user_id)
        .bind(expected)
        .execute(pool)
        .await?;

        if res.rows_affected() == 0 {
            return match get_canvas_project(pool, user_id, id).await? {
                Some(actual_row) => Err(DbError::RevisionConflict {
                    expected,
                    actual: actual_row.revision,
                }),
                None => Ok(None),
            };
        }
        return get_canvas_project(pool, user_id, id).await;
    }

    let res = sqlx::query(
        "UPDATE canvas_projects SET \
         title = COALESCE(?, title), \
         payload_json = COALESCE(?, payload_json), \
         revision = revision + 1, \
         updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(&title)
    .bind(&payload_json)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get_canvas_project(pool, user_id, id).await
}

pub async fn delete_canvas_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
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
    tx.commit().await?;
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

#[allow(clippy::too_many_arguments)]
pub async fn upsert_asset(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    kind: String,
    category: String,
    status: String,
    title: String,
    folder_id: String,
    primary_version_id: String,
    payload_json: String,
) -> Result<AssetRow, DbError> {
    let now = now_rfc3339();
    let category = if category.trim().is_empty() {
        "other".to_string()
    } else {
        category
    };
    let status = if status.trim().is_empty() {
        "confirmed".to_string()
    } else {
        status
    };

    sqlx::query(
        "INSERT INTO assets \
         (id, user_id, folder_id, kind, category, status, primary_version_id, title, payload_json, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET \
         folder_id = excluded.folder_id, \
         kind = excluded.kind, \
         category = excluded.category, \
         status = excluded.status, \
         primary_version_id = excluded.primary_version_id, \
         title = excluded.title, \
         payload_json = excluded.payload_json, \
         updated_at = excluded.updated_at \
         WHERE assets.user_id = excluded.user_id",
    )
    .bind(id)
    .bind(user_id)
    .bind(&folder_id)
    .bind(&kind)
    .bind(&category)
    .bind(&status)
    .bind(&primary_version_id)
    .bind(&title)
    .bind(&payload_json)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;

    get_asset(pool, user_id, id)
        .await?
        .ok_or_else(|| DbError::Conflict("素材 ID 已被其他工作区占用".to_string()))
}

pub async fn move_assets_folder(
    pool: &SqlitePool,
    user_id: &str,
    asset_ids: &[String],
    folder_id: &str,
) -> Result<Vec<String>, DbError> {
    let now = now_rfc3339();
    let mut tx = pool.begin().await?;
    let mut moved = Vec::new();
    for raw_id in asset_ids {
        let id = raw_id.trim();
        if id.is_empty() {
            continue;
        }
        let res = sqlx::query(
            "UPDATE assets SET folder_id = ?, updated_at = ? WHERE id = ? AND user_id = ?",
        )
        .bind(folder_id)
        .bind(&now)
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() > 0 {
            moved.push(id.to_string());
        }
    }
    tx.commit().await?;
    Ok(moved)
}

const TASK_SELECT: &str = "SELECT id, user_id, COALESCE(project_id, '') AS project_id, client_operation_id, \
    COALESCE(type, '') AS task_type, COALESCE(status, '') AS status, \
    COALESCE(stage, '') AS stage, COALESCE(progress, 0) AS progress, \
    COALESCE(prompt, '') AS prompt, COALESCE(operation, '') AS operation, \
    COALESCE(provider, '') AS provider, COALESCE(model, '') AS model, \
    COALESCE(provider_request_id, '') AS provider_request_id, \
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
    let mut sql = format!("{TASK_SELECT} WHERE user_id = ?");

    if project_id.is_some_and(|p| !p.trim().is_empty()) {
        sql.push_str(" AND project_id = ?");
    }
    if active_only {
        sql.push_str(" AND status IN ('queued', 'running', 'text_replay')");
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");

    let mut q = sqlx::query_as::<_, TaskRow>(&sql).bind(user_id);
    if let Some(pid) = project_id.filter(|p| !p.trim().is_empty()) {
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

/// 创建任务；若提供 `client_operation_id` 且同工作区已存在，则直接返回原任务（1:1 幂等契约）。
pub async fn create_task(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateTaskInput,
) -> Result<TaskRow, DbError> {
    let client_op = input
        .client_operation_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(op_id) = client_op.as_deref() {
        let sql = format!("{TASK_SELECT} WHERE user_id = ? AND client_operation_id = ? LIMIT 1");
        if let Some(existing) = sqlx::query_as::<_, TaskRow>(&sql)
            .bind(user_id)
            .bind(op_id)
            .fetch_optional(pool)
            .await?
        {
            return Ok(existing.with_outcome());
        }
    }

    let now = now_rfc3339();
    let row = TaskRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        project_id: input.project_id,
        client_operation_id: client_op,
        task_type: input.task_type,
        status: "queued".to_string(),
        stage: "queued".to_string(),
        progress: 0,
        prompt: input.prompt,
        operation: input.operation,
        provider: input.provider,
        model: input.model,
        provider_request_id: String::new(),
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

    sqlx::query(
        "INSERT INTO tasks \
         (id, user_id, project_id, client_operation_id, type, status, stage, progress, prompt, \
          operation, provider, model, provider_request_id, input_json, result_json, text_draft, \
          error, error_code, attempts, started_at, completed_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.project_id)
    .bind(&row.client_operation_id)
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
    .execute(pool)
    .await?;

    Ok(row.with_outcome())
}

pub async fn cancel_task(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<TaskRow>, DbError> {
    let Some(mut task) = get_task(pool, user_id, id).await? else {
        return Ok(None);
    };
    if matches!(task.status.as_str(), "succeeded" | "failed" | "cancelled") {
        return Ok(Some(task));
    }
    let now = now_rfc3339();
    task.status = "cancelled".to_string();
    task.stage = "cancelled".to_string();
    task.completed_at = Some(now.clone());
    task.updated_at = now;

    sqlx::query(
        "UPDATE tasks SET status = ?, stage = ?, completed_at = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND status IN ('queued', 'running', 'text_replay')",
    )
    .bind(&task.status)
    .bind(&task.stage)
    .bind(&task.completed_at)
    .bind(&task.updated_at)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;

    get_task(pool, user_id, id).await
}

/// 服务重启时将上次异常中断的 `running` 任务重新放回队列（超过最大重试次数的则标记失败）。
pub async fn requeue_interrupted_tasks(pool: &SqlitePool, max_attempts: i64) -> Result<u64, DbError> {
    let now = now_rfc3339();
    sqlx::query(
        "UPDATE tasks SET status = 'failed', stage = 'failed', \
         error = '任务执行因进程重启中断且超过最大重试次数', error_code = 'INTERRUPTED', \
         completed_at = ?, updated_at = ? \
         WHERE status = 'running' AND attempts >= ?",
    )
    .bind(&now)
    .bind(&now)
    .bind(max_attempts)
    .execute(pool)
    .await?;

    let res = sqlx::query(
        "UPDATE tasks SET status = 'queued', stage = 'queued', updated_at = ? \
         WHERE status = 'running'",
    )
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// 原子认领队列中最早的一条 `queued` 任务并流转为 `running`。
pub async fn claim_next_queued_task(pool: &SqlitePool) -> Result<Option<TaskRow>, DbError> {
    let sql = format!("{TASK_SELECT} WHERE status = 'queued' ORDER BY created_at ASC LIMIT 1");
    let Some(mut task) = sqlx::query_as::<_, TaskRow>(&sql)
        .fetch_optional(pool)
        .await?
    else {
        return Ok(None);
    };

    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE tasks SET status = 'running', stage = 'running', attempts = attempts + 1, \
         started_at = COALESCE(started_at, ?), updated_at = ? \
         WHERE id = ? AND status = 'queued'",
    )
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

pub async fn complete_task_succeeded(
    pool: &SqlitePool,
    id: &str,
    result_json: &str,
    text_draft: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE tasks SET status = 'succeeded', stage = 'completed', progress = 100, \
         result_json = ?, text_draft = ?, completed_at = ?, updated_at = ? \
         WHERE id = ? AND status = 'running'",
    )
    .bind(result_json)
    .bind(text_draft)
    .bind(&now)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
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
        "UPDATE tasks SET provider_request_id = ?, updated_at = ? WHERE id = ? AND status = 'running'",
    )
    .bind(provider_request_id)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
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
pub use crate::repo_phase3::*;
pub use crate::repo_projects::*;
pub use crate::repo_providers::*;
pub use crate::repo_refs::*;
pub use crate::repo_resources::*;
pub use crate::repo_settings::*;
pub use crate::repo_team::*;
pub use crate::repo_member_sessions::*;
