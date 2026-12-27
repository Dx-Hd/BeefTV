//! 媒体资源（`resources`）Repository 实现。

pub mod cleanup;
mod playback;
mod quota;
pub use quota::publish_upload;
pub(crate) use quota::publish_upload_in;
mod upload;
pub use playback::*;
pub use upload::*;

use crate::DbError;
use crate::models::ResourceRow;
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

/// 用于离线备份副本。不能用普通 Database::open，避免为不存在的路径建库或进行迁移。
pub async fn archived_s3_rows(config: &crate::DbConfig) -> Result<Vec<ResourceRow>, DbError> {
    use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
    let path = config.db_path();
    if !std::fs::symlink_metadata(&path)?.is_file()
        || ["-wal", "-journal"].iter().any(|ext| {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(ext);
            std::fs::symlink_metadata(sidecar).is_ok_and(|m| m.len() > 0)
        })
    {
        return Err(DbError::Invalid("请从已完成的 SQLite 备份副本读取对象清单".into()));
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .immutable(true)
        .pragma("query_only", "ON");
    let mut db = SqliteConnection::connect_with(&options).await?;
    let rows = sqlx::query_as(&format!("{RESOURCE_SELECT} WHERE provider='s3' ORDER BY user_id, id"))
        .fetch_all(&mut db)
        .await?;
    db.close().await?;
    Ok(rows)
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

/// 旧库可能只有文件名或原来的素材子目录。保留已登记的原件，拒绝借其他工作区的目录或文件读取。
pub async fn owns_legacy_local_path(pool: &SqlitePool, row: &ResourceRow) -> Result<bool, DbError> {
    let folder = row.object_key.split_once('/').map(|(folder, _)| folder);
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE id=?1 AND user_id=?2 AND object_key=?3
            AND coalesce(status,'ready')='ready' AND coalesce(provider,'local') IN ('','local'))
        AND NOT EXISTS(SELECT 1 FROM resources WHERE user_id<>?2
            AND (user_id=?4 COLLATE NOCASE OR (object_key=?3 COLLATE NOCASE
                AND coalesce(provider,'local') IN ('','local'))))
        AND NOT EXISTS(SELECT 1 FROM workspaces WHERE id=?4 COLLATE NOCASE AND id<>?2)
        AND NOT EXISTS(SELECT 1 FROM dxtv_teams WHERE id=?4 COLLATE NOCASE AND id<>?2)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.object_key)
    .bind(folder)
    .fetch_one(pool)
    .await?)
}

pub async fn create_resource(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateResourceInput,
) -> Result<ResourceRow, DbError> {
    create_stored_resource(pool, user_id, input, "", "").await
}

/// 产物和原单的交付进度必须同时可见。取消或另一轮领取先提交时，回滚本次资源行。
pub async fn publish_task_resource(
    pool: &SqlitePool,
    task: &crate::models::TaskRow,
    input: CreateResourceInput,
    progress: impl FnOnce(&ResourceRow) -> Option<String>,
) -> Result<Option<ResourceRow>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = create_resource_in(&mut tx, &task.user_id, input, "", "", None).await?;
    let receipt = progress(&row).ok_or_else(|| DbError::Invalid("任务交付回执无效".into()))?;
    if !crate::repo::checkpoint_delivery_in(
        &mut tx,
        &task.id,
        Some((&task.user_id, task.attempts)),
        &receipt,
        "DELIVERY_PENDING",
    )
    .await?
    {
        tx.rollback().await?;
        return Ok(None);
    }
    tx.commit().await?;
    Ok(Some(row))
}

/// 存储位置和 ready 状态一次提交，避免对象已经可见但存储配置仍为空。
pub async fn create_stored_resource(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateResourceInput,
    endpoint: &str,
    bucket: &str,
) -> Result<ResourceRow, DbError> {
    create_resource_with_receipt(pool, user_id, input, endpoint, bucket, None).await
}

/// 文件发布后资源和分片回执原子可见。失败重传沿用原资源 ID，避免破坏已存在的引用。
pub async fn create_resource_with_receipt(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateResourceInput,
    endpoint: &str,
    bucket: &str,
    receipt: Option<UploadCommit<'_>>,
) -> Result<ResourceRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = create_resource_in(&mut tx, user_id, input, endpoint, bucket, receipt).await?;
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn create_resource_in(
    tx: &mut sqlx::SqliteConnection,
    user_id: &str,
    input: CreateResourceInput,
    endpoint: &str,
    bucket: &str,
    receipt: Option<UploadCommit<'_>>,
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

    let key = receipt.as_ref().map(|r| r.key);
    let inserted=sqlx::query(
        "INSERT INTO resources \
         (id, user_id, kind, status, provider, endpoint, bucket, storage_setting_id, object_key, \
          public_url, mime_type, size, width, height, duration_ms, e_tag, playback_status, upload_key, \
          playback_object_key, playback_error, error, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET status='ready',provider=excluded.provider,endpoint=excluded.endpoint,
         bucket=excluded.bucket,storage_setting_id='',object_key=excluded.object_key,public_url=excluded.public_url,
         mime_type=excluded.mime_type,width=excluded.width,height=excluded.height,duration_ms=excluded.duration_ms,
         e_tag=excluded.e_tag,error='',updated_at=excluded.updated_at
         WHERE resources.user_id=excluded.user_id AND resources.upload_key=excluded.upload_key
         AND resources.kind=excluded.kind AND resources.size=excluded.size AND coalesce(resources.status,'ready')=?
         AND coalesce(resources.object_key,'')=?",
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
    .bind(key)
    .bind(&row.playback_object_key)
    .bind(&row.playback_error)
    .bind(&row.error)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .bind(receipt.as_ref().and_then(|v|v.retry).map(|v|v.status.as_str()))
    .bind(receipt.as_ref().and_then(|v|v.retry).map(|v|v.object_key.as_str()))
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(DbError::Conflict("上传记录已变化，请重新核对".into()));
    }
    if let Some(commit) = receipt.as_ref()
        && let UploadSource::Session(session) = commit.source
    {
        quota::consume(tx,user_id,session,commit.key,row.size).await?;
        let result = sqlx::query(
            "UPDATE rs_upload_sessions SET resource_id=?,last_seen=?
            WHERE id=? AND user_id=? AND upload_key=? AND resource_id IS NULL",
        )
        .bind(&row.id)
        .bind(Utc::now().timestamp())
        .bind(session)
        .bind(user_id)
        .bind(commit.key)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(DbError::Conflict("分片上传会话已发生变化".into()));
        }
    }
    if let Some(commit) = receipt
        && let UploadSource::Import(hash) = commit.source
    {
        let result = sqlx::query(
            "INSERT INTO rs_import_receipts(resource_id,request_hash) VALUES(?,?)
             ON CONFLICT(resource_id) DO UPDATE SET request_hash=excluded.request_hash
             WHERE rs_import_receipts.request_hash=excluded.request_hash",
        )
        .bind(&row.id)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(DbError::Conflict("远程导入参数已发生变化".into()));
        }
    }
    let actual =
        sqlx::query_as::<_, ResourceRow>(&format!("{RESOURCE_SELECT} WHERE id=? AND user_id=?"))
            .bind(&row.id)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    cleanup::track(tx,&actual).await?;
    Ok(actual)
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
