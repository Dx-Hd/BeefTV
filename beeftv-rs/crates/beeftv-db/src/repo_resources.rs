//! 媒体资源（`resources`）Repository 实现。

use crate::models::ResourceRow;
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub(crate) const RESOURCE_SELECT: &str = "SELECT id, user_id, COALESCE(kind, '') AS kind, \
    COALESCE(status, 'ready') AS status, COALESCE(provider, 'local') AS provider, \
    COALESCE(endpoint, '') AS endpoint, COALESCE(bucket, '') AS bucket, \
    COALESCE(storage_setting_id, '') AS storage_setting_id, \
    COALESCE(object_key, '') AS object_key, COALESCE(public_url, '') AS public_url, \
    COALESCE(mime_type, '') AS mime_type, COALESCE(size, 0) AS size, \
    COALESCE(width, 0) AS width, COALESCE(height, 0) AS height, \
    COALESCE(duration_ms, 0) AS duration_ms, COALESCE(e_tag, '') AS etag, \
    COALESCE(playback_status, 'none') AS playback_status, \
    COALESCE(playback_object_key, '') AS playback_object_key, \
    COALESCE(playback_error, '') AS playback_error, \
    COALESCE(error, '') AS error, \
    CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
    FROM resources";

#[derive(Debug, Clone)]
pub struct CreateResourceInput {
    pub id: Option<String>,
    pub kind: String,
    pub provider: String,
    pub object_key: String,
    pub public_url: String,
    pub mime_type: String,
    pub size: i64,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
    pub etag: String,
}

pub async fn list_resources(
    pool: &SqlitePool,
    user_id: &str,
    kind: Option<&str>,
    limit: i64,
) -> Result<Vec<ResourceRow>, DbError> {
    let limit = limit.clamp(1, 500);
    let mut sql = format!("{RESOURCE_SELECT} WHERE user_id = ?");
    if kind.is_some_and(|k| !k.trim().is_empty()) {
        sql.push_str(" AND kind = ?");
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");

    let mut q = sqlx::query_as::<_, ResourceRow>(&sql).bind(user_id);
    if let Some(k) = kind.filter(|k| !k.trim().is_empty()) {
        q = q.bind(k);
    }
    let rows = q.bind(limit).fetch_all(pool).await?;
    Ok(rows)
}

pub async fn get_resource(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<ResourceRow>, DbError> {
    let sql = format!("{RESOURCE_SELECT} WHERE id = ? AND user_id = ?");
    let row = sqlx::query_as::<_, ResourceRow>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn create_resource(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateResourceInput,
) -> Result<ResourceRow, DbError> {
    create_stored_resource(pool, user_id, input, "", "").await
}

/// 存储位置和 ready 状态一次提交，避免对象已经可见但存储配置仍为空。
pub async fn create_stored_resource(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateResourceInput,
    endpoint: &str,
    bucket: &str,
) -> Result<ResourceRow, DbError> {
    let now = now_rfc3339();
    let id = input
        .id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let public_url = if input.public_url.trim().is_empty() {
        format!("/api/resources/{id}/content")
    } else {
        input.public_url
    };

    let row = ResourceRow {
        id,
        user_id: user_id.to_string(),
        kind: input.kind,
        status: "ready".to_string(),
        provider: if input.provider.trim().is_empty() {
            "local".to_string()
        } else {
            input.provider
        },
        endpoint: endpoint.to_owned(),
        bucket: bucket.to_owned(),
        storage_setting_id: String::new(),
        object_key: input.object_key,
        public_url,
        mime_type: input.mime_type,
        size: input.size,
        width: input.width,
        height: input.height,
        duration_ms: input.duration_ms,
        etag: input.etag,
        playback_status: "none".to_string(),
        playback_object_key: String::new(),
        playback_error: String::new(),
        error: String::new(),
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query(
        "INSERT INTO resources \
         (id, user_id, kind, status, provider, endpoint, bucket, storage_setting_id, object_key, \
          public_url, mime_type, size, width, height, duration_ms, e_tag, playback_status, \
          playback_object_key, playback_error, error, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.kind)
    .bind(&row.status)
    .bind(&row.provider)
    .bind(&row.endpoint)
    .bind(&row.bucket)
    .bind(&row.storage_setting_id)
    .bind(&row.object_key)
    .bind(&row.public_url)
    .bind(&row.mime_type)
    .bind(row.size)
    .bind(row.width)
    .bind(row.height)
    .bind(row.duration_ms)
    .bind(&row.etag)
    .bind(&row.playback_status)
    .bind(&row.playback_object_key)
    .bind(&row.playback_error)
    .bind(&row.error)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;

    Ok(row)
}

pub async fn update_resource_media_meta(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    width: i64,
    height: i64,
    duration_ms: i64,
) -> Result<Option<ResourceRow>, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE resources SET width = ?, height = ?, duration_ms = ?, updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(width)
    .bind(height)
    .bind(duration_ms)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get_resource(pool, user_id, id).await
}

#[allow(clippy::too_many_arguments)]
pub async fn update_resource_storage(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    provider: &str,
    endpoint: &str,
    bucket: &str,
    object_key: &str,
    public_url: &str,
) -> Result<Option<ResourceRow>, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE resources \
         SET provider = ?, endpoint = ?, bucket = ?, object_key = ?, public_url = ?, updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(provider)
    .bind(endpoint)
    .bind(bucket)
    .bind(object_key)
    .bind(public_url)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get_resource(pool, user_id, id).await
}

pub async fn delete_resource(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<ResourceRow>, DbError> {
    let Some(existing) = get_resource(pool, user_id, id).await? else {
        return Ok(None);
    };
    sqlx::query("DELETE FROM resources WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(Some(existing))
}
