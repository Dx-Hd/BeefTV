//! 任务结果绑定（`task_bindings`）Repository 实现（对应原 `backend/internal/taskbinding`）。

use crate::models::TaskBindingRow;
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

const BINDING_SELECT: &str = "SELECT id, user_id, task_id, \
    COALESCE(canvas_project_id, '') AS canvas_project_id, \
    COALESCE(node_id, '') AS node_id, \
    COALESCE(target_type, 'canvas_node') AS target_type, \
    COALESCE(target_field, 'result') AS target_field, \
    COALESCE(status, 'pending') AS status, \
    COALESCE(delivered_resource_id, '') AS delivered_resource_id, \
    COALESCE(delivered_asset_id, '') AS delivered_asset_id, \
    COALESCE(error, '') AS error, \
    CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
    FROM task_bindings";

#[derive(Debug, Clone)]
pub struct CreateTaskBindingInput {
    pub task_id: String,
    pub canvas_project_id: String,
    pub node_id: String,
    pub target_type: String,
    pub target_field: String,
}

pub async fn create_task_binding(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateTaskBindingInput,
) -> Result<TaskBindingRow, DbError> {
    let mut connection = pool.acquire().await?;
    insert_task_binding(&mut connection, user_id, input).await
}

pub(crate) async fn insert_task_binding(
    connection: &mut sqlx::SqliteConnection,
    user_id: &str,
    input: CreateTaskBindingInput,
) -> Result<TaskBindingRow, DbError> {
    let now = now_rfc3339();
    let row = TaskBindingRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        task_id: input.task_id,
        canvas_project_id: input.canvas_project_id,
        node_id: input.node_id,
        target_type: if input.target_type.trim().is_empty() {
            "canvas_node".to_string()
        } else {
            input.target_type
        },
        target_field: if input.target_field.trim().is_empty() {
            "result".to_string()
        } else {
            input.target_field
        },
        status: "pending".to_string(),
        delivered_resource_id: String::new(),
        delivered_asset_id: String::new(),
        error: String::new(),
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query(
        "INSERT INTO task_bindings \
         (id, user_id, task_id, canvas_project_id, node_id, target_type, target_field, status, \
          delivered_resource_id, delivered_asset_id, error, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.task_id)
    .bind(&row.canvas_project_id)
    .bind(&row.node_id)
    .bind(&row.target_type)
    .bind(&row.target_field)
    .bind(&row.status)
    .bind(&row.delivered_resource_id)
    .bind(&row.delivered_asset_id)
    .bind(&row.error)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(connection)
    .await?;

    Ok(row)
}

pub async fn list_task_bindings_by_task(
    pool: &SqlitePool,
    user_id: &str,
    task_id: &str,
) -> Result<Vec<TaskBindingRow>, DbError> {
    let sql = format!("{BINDING_SELECT} WHERE user_id = ? AND task_id = ? ORDER BY created_at ASC");
    let rows = sqlx::query_as::<_, TaskBindingRow>(&sql)
        .bind(user_id)
        .bind(task_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn list_task_bindings_by_canvas(
    pool: &SqlitePool,
    user_id: &str,
    canvas_project_id: &str,
) -> Result<Vec<TaskBindingRow>, DbError> {
    let sql = format!(
        "{BINDING_SELECT} WHERE user_id = ? AND canvas_project_id = ? ORDER BY created_at DESC"
    );
    let rows = sqlx::query_as::<_, TaskBindingRow>(&sql)
        .bind(user_id)
        .bind(canvas_project_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn mark_task_binding_delivered(
    pool: &SqlitePool,
    id: &str,
    delivered_resource_id: &str,
    delivered_asset_id: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE task_bindings SET status = 'delivered', delivered_resource_id = ?, \
         delivered_asset_id = ?, error = '', updated_at = ? WHERE id = ?",
    )
    .bind(delivered_resource_id)
    .bind(delivered_asset_id)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn mark_task_binding_failed(
    pool: &SqlitePool,
    id: &str,
    error: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE task_bindings SET status = 'failed', error = ?, updated_at = ? WHERE id = ?",
    )
    .bind(error)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}
