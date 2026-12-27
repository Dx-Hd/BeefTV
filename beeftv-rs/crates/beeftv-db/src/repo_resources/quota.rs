//! File quota is checked under the same SQLite write lock as the session or file.
//! Daily totals include open reservations. Only a matching, still-open reservation
//! may be refunded, even when a process reopens the database on the following day.
use super::{
    CreateResourceInput, DbError, ResourceRow, UploadCommit, UploadSource, create_resource_in,
};
use crate::repo_user_data::{file_policy, stored_bytes};
use chrono::Utc;
use sqlx::{SqliteConnection, SqlitePool};

type Result<T> = std::result::Result<T, DbError>;

pub(super) async fn ensure(db: &mut SqliteConnection) -> Result<()> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS user_daily_upload_usages (
            id TEXT PRIMARY KEY, user_id TEXT NOT NULL, day TEXT NOT NULL, bytes INTEGER NOT NULL,
            created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_user_daily_upload_day ON user_daily_upload_usages(user_id,day)",
        "CREATE TABLE IF NOT EXISTS user_upload_reservations (
            id TEXT PRIMARY KEY, user_id TEXT NOT NULL, identity TEXT NOT NULL, day TEXT NOT NULL,
            size INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_user_upload_reservation_identity ON user_upload_reservations(user_id,identity)",
    ] {
        sqlx::query(sql).execute(&mut *db).await?;
    }
    Ok(())
}

fn mismatch() -> DbError {
    DbError::Conflict("上传预留记录与会话不一致，请核对后重试".into())
}

async fn charge(
    db: &mut SqliteConnection,
    user: &str,
    size: i64,
    key: Option<&str>,
    hosted: bool,
) -> Result<String> {
    if user.trim().is_empty() || size <= 0 {
        return Err(DbError::Invalid("需要有效工作区和文件大小".into()));
    }
    let policy = file_policy(db, hosted).await?;
    let stored = stored_bytes(db, user).await?;
    let pending: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(r.size),0) FROM user_upload_reservations r
         WHERE r.user_id=? AND r.size>0 AND NOT EXISTS(
            SELECT 1 FROM resources f WHERE f.user_id=r.user_id AND f.upload_key=r.identity AND f.status='ready')",
    ).bind(user).fetch_one(&mut *db).await?;
    // Repairing a missing file does not allocate a second copy of the resource.
    let replaces: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE user_id=? AND upload_key=? AND status='ready' AND size=?)",
    ).bind(user).bind(key).bind(size).fetch_one(&mut *db).await?;
    if !replaces && stored.saturating_add(pending).saturating_add(size) >= policy.stored {
        return Err(DbError::UploadQuota(
            "账号文件容量不足，请清理文件后重试".into(),
        ));
    }
    let day = Utc::now().date_naive().to_string();
    if size >= policy.daily {
        return Err(daily_limit());
    }
    let result = sqlx::query(
        "INSERT INTO user_daily_upload_usages(id,user_id,day,bytes,created_at,updated_at)
         VALUES(?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)
         ON CONFLICT(user_id,day) DO UPDATE SET bytes=bytes+excluded.bytes, updated_at=CURRENT_TIMESTAMP
         WHERE typeof(bytes)='integer' AND bytes>=0 AND bytes<?",
    ).bind(format!("{user}:{day}")).bind(user).bind(&day).bind(size).bind(policy.daily-size)
        .execute(db).await?;
    if result.rows_affected() != 1 {
        return Err(daily_limit());
    }
    Ok(day)
}

fn daily_limit() -> DbError {
    DbError::UploadQuota("账号 UTC 当日上传总量已达上限".into())
}

pub(super) async fn reserve(
    db: &mut SqliteConnection,
    user: &str,
    session: &str,
    key: &str,
    size: i64,
    hosted: bool,
) -> Result<()> {
    if key.trim().is_empty() || session.trim().is_empty() {
        return Err(mismatch());
    }
    let id = format!("rs-chunk:{session}");
    let prior: Option<(String, i64)> = sqlx::query_as(
        "SELECT id,size FROM user_upload_reservations WHERE user_id=? AND identity=?",
    )
    .bind(user)
    .bind(key)
    .fetch_optional(&mut *db)
    .await?;
    if let Some((owner, bytes)) = prior {
        return if owner == id && bytes == size {
            Ok(())
        } else {
            Err(mismatch())
        };
    }
    let day = charge(db, user, size, Some(key), hosted).await?;
    sqlx::query(
        "INSERT INTO user_upload_reservations(id,user_id,identity,day,size,created_at,updated_at)
         VALUES(?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
    )
    .bind(id)
    .bind(user)
    .bind(key)
    .bind(day)
    .bind(size)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn release(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
    key: &str,
) -> Result<()> {
    let row: Option<(String,i64)> = sqlx::query_as(
        "DELETE FROM user_upload_reservations WHERE user_id=? AND id=? AND identity=? RETURNING day,size",
    ).bind(user).bind(format!("rs-chunk:{id}")).bind(key).fetch_optional(&mut *db).await?;
    // Old Rust sessions had no quota witness. Never infer a refund from aggregate totals.
    if let Some((day, size)) = row {
        let r = sqlx::query(
            "UPDATE user_daily_upload_usages SET bytes=bytes-?,updated_at=CURRENT_TIMESTAMP
            WHERE user_id=? AND day=? AND bytes>=? AND ?>0",
        )
        .bind(size)
        .bind(user)
        .bind(day)
        .bind(size)
        .bind(size)
        .execute(db)
        .await?;
        if r.rows_affected() != 1 {
            return Err(mismatch());
        }
    }
    Ok(())
}

pub(super) async fn consume(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
    key: &str,
    size: i64,
) -> Result<()> {
    let r = sqlx::query(
        "DELETE FROM user_upload_reservations WHERE user_id=? AND id=? AND identity=? AND size=?",
    )
    .bind(user)
    .bind(format!("rs-chunk:{id}"))
    .bind(key)
    .bind(size)
    .execute(db)
    .await?;
    if r.rows_affected() != 1 {
        return Err(mismatch());
    }
    Ok(())
}

/// Ordinary uploads and imports share their daily and stored limits with chunked files.
/// Existing pre-quota sessions are charged once, before their receipt is published.
pub async fn publish_upload(
    pool: &SqlitePool,
    user: &str,
    input: CreateResourceInput,
    receipt: Option<UploadCommit<'_>>,
    hosted: bool,
) -> Result<ResourceRow> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = publish_upload_in(&mut tx, user, input, receipt, hosted).await?;
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn publish_upload_in(
    db: &mut SqliteConnection,
    user: &str,
    input: CreateResourceInput,
    receipt: Option<UploadCommit<'_>>,
    hosted: bool,
) -> Result<ResourceRow> {
    let key = receipt.as_ref().map(|r| r.key);
    if let Some(UploadCommit {
        source: UploadSource::Session(id),
        key,
        ..
    }) = &receipt
    {
        reserve(db, user, id, key, input.size, hosted).await?;
    } else {
        charge(db, user, input.size, key, hosted).await?;
    }
    create_resource_in(db, user, input, "", "", receipt).await
}
