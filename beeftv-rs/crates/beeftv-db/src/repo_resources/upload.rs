use super::{DbError, RESOURCE_SELECT, ResourceRow, SqlitePool, Utc};

const SESSION_TTL: i64 = 90 * 60;
const MAX_OPEN: i64 = 32;

pub async fn ensure_upload_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let has_key: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('resources') WHERE name='upload_key')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_key {
        sqlx::query("ALTER TABLE resources ADD COLUMN upload_key TEXT")
            .execute(&mut *tx)
            .await?;
    }
    for sql in [
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_resources_user_upload_key ON resources(user_id,upload_key)
            WHERE upload_key IS NOT NULL AND upload_key<>''",
        "CREATE TABLE IF NOT EXISTS rs_upload_sessions (
            id TEXT PRIMARY KEY,user_id TEXT NOT NULL,upload_key TEXT NOT NULL,
            request_json TEXT NOT NULL,parts_json TEXT NOT NULL DEFAULT '{}',
            resource_id TEXT REFERENCES resources(id) ON DELETE CASCADE,last_seen INTEGER NOT NULL,
            UNIQUE(user_id,upload_key))",
        "CREATE INDEX IF NOT EXISTS idx_rs_upload_sessions_expiry ON rs_upload_sessions(user_id,resource_id,last_seen)",
        "CREATE TABLE IF NOT EXISTS rs_import_receipts (
            resource_id TEXT PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
            request_hash TEXT NOT NULL)",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    super::quota::ensure(&mut tx).await?;
    super::cleanup::ensure(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Clone, Copy)]
pub enum UploadSource<'a> {
    Multipart,
    Session(&'a str),
    Import(&'a str),
}

pub struct UploadCommit<'a> {
    pub key: &'a str,
    pub source: UploadSource<'a>,
    pub retry: Option<&'a ResourceRow>,
}

pub async fn import_hash(
    pool: &SqlitePool,
    user: &str,
    resource: &str,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT request_hash FROM rs_import_receipts i JOIN resources r ON r.id=i.resource_id
         WHERE r.user_id=? AND i.resource_id=?",
    )
    .bind(user)
    .bind(resource)
    .fetch_optional(pool)
    .await?)
}

#[derive(sqlx::FromRow, Clone)]
pub struct UploadSession {
    pub id: String,
    pub upload_key: String,
    pub request_json: String,
    pub parts_json: String,
    pub resource_id: Option<String>,
}

pub async fn resource_by_upload_key(
    pool: &SqlitePool,
    user: &str,
    key: &str,
) -> Result<Option<ResourceRow>, DbError> {
    Ok(sqlx::query_as(&format!(
        "{RESOURCE_SELECT} WHERE user_id=? AND upload_key=?"
    ))
    .bind(user)
    .bind(key)
    .fetch_optional(pool)
    .await?)
}

pub async fn resource_lock_keys(
    pool: &SqlitePool,
    user: &str,
    ids: &[&str],
) -> Result<Vec<String>, DbError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    Ok(sqlx::query_scalar("SELECT coalesce(upload_key,id) FROM resources WHERE user_id=? AND id IN (SELECT value FROM json_each(?))")
        .bind(user).bind(serde_json::json!(ids).to_string()).fetch_all(pool).await?)
}

pub async fn resource_upload_key(
    pool: &SqlitePool,
    user: &str,
    id: &str,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT upload_key FROM resources WHERE user_id=? AND id=? AND upload_key IS NOT NULL",
    )
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

pub async fn expire_uploads(pool: &SqlitePool, user: &str) -> Result<Vec<String>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let expired:Vec<(String,String)>=sqlx::query_as(
        "DELETE FROM rs_upload_sessions WHERE user_id=? AND resource_id IS NULL AND last_seen<? RETURNING id,upload_key"
    ).bind(user).bind(Utc::now().timestamp()-SESSION_TTL).fetch_all(&mut *tx).await?;
    for (id, key) in &expired {
        super::quota::release(&mut tx, user, id, key).await?;
    }
    tx.commit().await?;
    Ok(expired.into_iter().map(|(id, _)| id).collect())
}

pub async fn cancel_upload_session(pool: &SqlitePool, user: &str, id: &str) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let key:Option<String>=sqlx::query_scalar(
        "DELETE FROM rs_upload_sessions WHERE user_id=? AND id=? AND resource_id IS NULL RETURNING upload_key"
    ).bind(user).bind(id).fetch_optional(&mut *tx).await?;
    let key = key.ok_or_else(|| DbError::Conflict("上传已完成或会话不存在".into()))?;
    super::quota::release(&mut tx, user, id, &key).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn upload_session(
    pool: &SqlitePool,
    user: &str,
    id: &str,
) -> Result<UploadSession, DbError> {
    sqlx::query_as(
        "SELECT id,upload_key,request_json,parts_json,resource_id FROM rs_upload_sessions
         WHERE id=? AND user_id=? AND (resource_id IS NOT NULL OR last_seen>=?)",
    )
    .bind(id)
    .bind(user)
    .bind(Utc::now().timestamp() - SESSION_TTL)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| DbError::NotFound("上传会话不存在或已过期".into()))
}

pub async fn session_for_key(
    pool: &SqlitePool,
    user: &str,
    key: &str,
) -> Result<Option<UploadSession>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id,upload_key,request_json,parts_json,resource_id FROM rs_upload_sessions
        WHERE user_id=? AND upload_key=? AND (resource_id IS NOT NULL OR last_seen>=?)",
    )
    .bind(user)
    .bind(key)
    .bind(Utc::now().timestamp() - SESSION_TTL)
    .fetch_optional(pool)
    .await?)
}

/// None 表示该工作区的活动会话数已达上限。已完成的记录只保存回执，不占活动名额。
pub async fn begin_upload_session(
    pool: &SqlitePool,
    user: &str,
    input: &UploadSession,
    hosted: bool,
) -> Result<Option<UploadSession>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = Utc::now().timestamp();
    let existing:Option<UploadSession>=sqlx::query_as(
        "SELECT id,upload_key,request_json,parts_json,resource_id FROM rs_upload_sessions WHERE user_id=? AND upload_key=?"
    ).bind(user).bind(&input.upload_key).fetch_optional(&mut *tx).await?;
    let is_active = existing.as_ref().is_some_and(|v| v.resource_id.is_none());
    let mut row = existing.unwrap_or_else(|| input.clone());
    if row.request_json != input.request_json {
        return Err(DbError::Conflict("上传编号已绑定其他文件或参数".into()));
    }
    if row.resource_id != input.resource_id {
        if input.resource_id.is_some() {
            return Err(DbError::Conflict("上传记录已变化，请重试".into()));
        }
        row.parts_json = "{}".into();
        row.resource_id = None;
    }
    if row.resource_id.is_none() {
        if !is_active {
            let active: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM rs_upload_sessions WHERE user_id=? AND resource_id IS NULL",
            )
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
            if active >= MAX_OPEN {
                return Ok(None);
            }
        }
        let size = serde_json::from_str::<serde_json::Value>(&row.request_json)
            .ok()
            .and_then(|v| v["size"].as_i64())
            .filter(|n| *n > 0)
            .ok_or_else(|| DbError::Invalid("上传会话大小无效".into()))?;
        super::quota::reserve(&mut tx, user, &row.id, &row.upload_key, size, hosted).await?;
    }
    sqlx::query("INSERT INTO rs_upload_sessions(id,user_id,upload_key,request_json,parts_json,resource_id,last_seen)
        VALUES(?,?,?,?,?,?,?) ON CONFLICT(user_id,upload_key) DO UPDATE SET
        last_seen=excluded.last_seen,resource_id=excluded.resource_id,parts_json=excluded.parts_json")
        .bind(&row.id).bind(user).bind(&row.upload_key).bind(&row.request_json).bind(&row.parts_json)
        .bind(&row.resource_id).bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(row))
}

pub async fn save_upload_parts(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    parts: &str,
) -> Result<(), DbError> {
    let result = sqlx::query(
        "UPDATE rs_upload_sessions SET last_seen=?,parts_json=?
          WHERE id=? AND user_id=? AND resource_id IS NULL",
    )
    .bind(Utc::now().timestamp())
    .bind(parts)
    .bind(id)
    .bind(user)
    .execute(pool)
    .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("上传会话状态已变化".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Database,
        repo::{self, CreateResourceInput},
    };
    const KEY: &str = "b17fe42f8cfa535152295e4cfb6cb43c20bafca8e109a687a322ad38846fd26c";

    #[tokio::test]
    async fn go_v59_interrupted_upload_reopens_without_minting_a_second_resource() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        sqlx::raw_sql(include_str!("../../tests/fixtures/go_v59_schema.sql"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO resources(id,user_id,kind,status,provider,object_key,mime_type,size,upload_key,created_at,updated_at)
              VALUES('from-go','a','file','pending','local','old.bin','application/octet-stream',10,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
            .bind(KEY).execute(pool).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        assert!(
            resource_by_upload_key(pool, "b", KEY)
                .await
                .unwrap()
                .is_none()
        );
        let pending = resource_by_upload_key(pool, "a", KEY)
            .await
            .unwrap()
            .unwrap();
        let input = CreateResourceInput {
            id: Some(pending.id.clone()),
            kind: "file".into(),
            provider: "local".into(),
            object_key: "a/resumed.bin".into(),
            public_url: String::new(),
            mime_type: "application/octet-stream".into(),
            size: 10,
            width: 0,
            height: 0,
            duration_ms: 0,
            etag: "verified".into(),
        };
        let failed = repo::create_resource_with_receipt(
            pool,
            "a",
            input.clone(),
            "",
            "",
            Some(UploadCommit {
                key: KEY,
                source: UploadSource::Session("expired"),
                retry: Some(&pending),
            }),
        )
        .await;
        assert!(matches!(failed, Err(DbError::Conflict(_))));
        assert_eq!(
            resource_by_upload_key(pool, "a", KEY)
                .await
                .unwrap()
                .unwrap()
                .status,
            "pending"
        );
        let session = UploadSession {
            id: "restarted".into(),
            upload_key: KEY.into(),
            request_json: r#"{"size":10}"#.into(),
            parts_json: "{}".into(),
            resource_id: None,
        };
        begin_upload_session(pool, "a", &session, true)
            .await
            .unwrap()
            .unwrap();
        let saved = repo::create_resource_with_receipt(
            pool,
            "a",
            input,
            "",
            "",
            Some(UploadCommit {
                key: KEY,
                source: UploadSource::Session(&session.id),
                retry: Some(&pending),
            }),
        )
        .await
        .unwrap();
        assert_eq!(saved.id, pending.id);
        assert_eq!(saved.status, "ready");
        assert_eq!(
            upload_session(pool, "a", "restarted")
                .await
                .unwrap()
                .resource_id
                .as_deref(),
            Some("from-go")
        );
        assert_eq!(
            repo::list_resources(pool, "a", None, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        sqlx::query("UPDATE rs_upload_sessions SET last_seen=0")
            .execute(pool)
            .await
            .unwrap();
        assert!(expire_uploads(pool, "a").await.unwrap().is_empty());
        assert_eq!(db.schema_status().await.unwrap().current, 59);
    }
}
