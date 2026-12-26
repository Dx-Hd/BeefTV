//! 个人账号、登录保护和网站会话。旧版 Go SQLite 时间使用空格分隔日期和时间。
use super::now_rfc3339;
use crate::{DbError, models::TeamUserRow};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use sqlx::SqlitePool;
use uuid::Uuid;

fn auth_time(value: &str) -> Option<DateTime<Utc>> {
    let value = value.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(value) {
        return Some(t.to_utc());
    }
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|t| t.and_utc())
}

pub(super) fn auth_expired(value: &str) -> bool {
    auth_time(value).is_none_or(|end| end <= Utc::now())
}

pub fn login_is_locked(value: Option<&str>) -> bool {
    value.is_some_and(|t| auth_time(t).is_none_or(|end| end > Utc::now()))
}

pub enum LoginCredential<'a> {
    Account(&'a TeamUserRow),
    Member { id: &'a str, password_hash: &'a str },
}

// 校验在事务外执行。计数和锁定由同一条写语句完成，旧请求不能锁住已换密的账号。
pub async fn record_login_failure(
    pool: &SqlitePool,
    credential: LoginCredential<'_>,
) -> Result<(), DbError> {
    let (table, id, hash) = match credential {
        LoginCredential::Account(user) => (
            "dxtv_team_users",
            user.id.as_str(),
            user.password_hash.as_str(),
        ),
        LoginCredential::Member { id, password_hash } => ("dxtv_team_members", id, password_hash),
    };
    let now = Utc::now();
    sqlx::query(&format!(
        "UPDATE {table} SET
          login_failures=CASE WHEN COALESCE(login_failures,0)+1 >= ? THEN 0 ELSE COALESCE(login_failures,0)+1 END,
          locked_until=CASE WHEN COALESCE(login_failures,0)+1 >= ? THEN ? ELSE NULL END,
          updated_at=?
         WHERE id=? AND active=1 AND password_hash=?
           AND (locked_until IS NULL OR julianday(locked_until)<=julianday('now'))"
    ))
    .bind(MAX_LOGIN_FAILURES).bind(MAX_LOGIN_FAILURES)
    .bind((now+Duration::minutes(LOCKOUT_MINUTES)).to_rfc3339())
    .bind(now.to_rfc3339()).bind(id).bind(hash)
    .execute(pool).await?;
    Ok(())
}

pub const MAX_LOGIN_FAILURES: i64 = 5;
pub const LOCKOUT_MINUTES: i64 = 15;
pub const SESSION_TTL_DAYS: i64 = 7;

// ---------- 团队账号与会话 ----------

pub async fn count_team_users(pool: &SqlitePool) -> Result<i64, DbError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dxtv_team_users")
        .fetch_one(pool)
        .await?;
    Ok(count)
}

pub async fn find_team_user_by_login(
    pool: &SqlitePool,
    login: &str,
) -> Result<Option<TeamUserRow>, DbError> {
    let row = sqlx::query_as::<_, TeamUserRow>(
        "SELECT id, login, COALESCE(display_name, '') AS display_name, \
         password_hash, COALESCE(active, 0) AS active, \
         COALESCE(login_failures, 0) AS login_failures, \
         CAST(locked_until AS TEXT) AS locked_until, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_users WHERE LOWER(login) = LOWER(?) LIMIT 1",
    )
    .bind(login.trim())
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn get_team_user(pool: &SqlitePool, id: &str) -> Result<Option<TeamUserRow>, DbError> {
    let row = sqlx::query_as::<_, TeamUserRow>(
        "SELECT id, login, COALESCE(display_name, '') AS display_name, \
         password_hash, COALESCE(active, 0) AS active, \
         COALESCE(login_failures, 0) AS login_failures, \
         CAST(locked_until AS TEXT) AS locked_until, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn first_team_user_id(pool: &SqlitePool) -> Result<Option<String>, DbError> {
    Ok(
        sqlx::query_scalar(
            "SELECT id FROM dxtv_team_users ORDER BY created_at ASC, id ASC LIMIT 1",
        )
        .fetch_optional(pool)
        .await?,
    )
}

pub async fn is_first_team_user(pool: &SqlitePool, user_id: &str) -> Result<bool, DbError> {
    Ok(first_team_user_id(pool).await?.as_deref() == Some(user_id))
}

pub async fn register_team_user_with_session(
    pool: &SqlitePool,
    login: String,
    display_name: String,
    password_hash: String,
    session_secret_hash: String,
) -> Result<TeamUserRow, DbError> {
    let mut tx = pool.begin().await?;
    let exists: Option<String> =
        sqlx::query_scalar("SELECT id FROM dxtv_team_users WHERE LOWER(login) = LOWER(?) LIMIT 1")
            .bind(&login)
            .fetch_optional(&mut *tx)
            .await?;
    if exists.is_some() {
        return Err(DbError::Conflict("该账号已存在，请直接登录".to_string()));
    }

    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let expires_str = (now + Duration::days(SESSION_TTL_DAYS)).to_rfc3339();
    let user = TeamUserRow {
        id: Uuid::new_v4().to_string(),
        login,
        display_name,
        password_hash,
        active: true,
        login_failures: 0,
        locked_until: None,
        created_at: now_str.clone(),
        updated_at: now_str.clone(),
    };

    sqlx::query(
        "INSERT INTO dxtv_team_users \
         (id, login, display_name, password_hash, active, login_failures, locked_until, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 1, 0, NULL, ?, ?)",
    )
    .bind(&user.id)
    .bind(&user.login)
    .bind(&user.display_name)
    .bind(&user.password_hash)
    .bind(&user.created_at)
    .bind(&user.updated_at)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO dxtv_team_user_sessions (secret_hash, user_id, expires_at, created_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(&session_secret_hash)
    .bind(&user.id)
    .bind(&expires_str)
    .bind(&now_str)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(user)
}

pub async fn create_team_user_session(
    pool: &SqlitePool,
    user_id: &str,
    session_secret_hash: &str,
) -> Result<(), DbError> {
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let expires_str = (now + Duration::days(SESSION_TTL_DAYS)).to_rfc3339();
    sqlx::query(
        "INSERT INTO dxtv_team_user_sessions (secret_hash, user_id, expires_at, created_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(session_secret_hash)
    .bind(user_id)
    .bind(&expires_str)
    .bind(&now_str)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn resolve_team_user_by_session_hash(
    pool: &SqlitePool,
    session_secret_hash: &str,
) -> Result<Option<TeamUserRow>, DbError> {
    #[derive(sqlx::FromRow)]
    struct SessionLookup {
        user_id: String,
        expires_at: String,
    }
    let Some(sess) = sqlx::query_as::<_, SessionLookup>(
        "SELECT user_id, CAST(expires_at AS TEXT) AS expires_at \
         FROM dxtv_team_user_sessions WHERE secret_hash = ?",
    )
    .bind(session_secret_hash)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };

    if auth_expired(&sess.expires_at) {
        let _ = sqlx::query("DELETE FROM dxtv_team_user_sessions WHERE secret_hash = ?")
            .bind(session_secret_hash)
            .execute(pool)
            .await;
        return Ok(None);
    }

    let user = get_team_user(pool, &sess.user_id).await?;
    Ok(user.filter(|u| u.active))
}

pub async fn delete_team_user_session(
    pool: &SqlitePool,
    session_secret_hash: &str,
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM dxtv_team_user_sessions WHERE secret_hash = ?")
        .bind(session_secret_hash)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_team_user_password(
    pool: &SqlitePool,
    user_id: &str,
    new_password_hash: &str,
) -> Result<bool, DbError> {
    let res =
        sqlx::query("UPDATE dxtv_team_users SET password_hash = ?, updated_at = ? WHERE id = ?")
            .bind(new_password_hash)
            .bind(now_rfc3339())
            .bind(user_id)
            .execute(pool)
            .await?;
    Ok(res.rows_affected() > 0)
}
