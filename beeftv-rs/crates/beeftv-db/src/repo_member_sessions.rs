//! 成员会话绑定到选定团队的成员记录，与网站账号会话各自失效。
use crate::{DbError, models::TeamMemberRow};
use chrono::{Duration, Utc};
use sqlx::SqlitePool;

pub async fn create_member_session(
    pool: &SqlitePool,
    member_id: &str,
    secret_hash: &str,
) -> Result<(), DbError> {
    let now = Utc::now();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM dxtv_team_sessions WHERE member_id = ? AND julianday(expires_at) <= julianday('now')")
        .bind(member_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO dxtv_team_sessions (secret_hash, member_id, expires_at, created_at) VALUES (?, ?, ?, ?)")
        .bind(secret_hash)
        .bind(member_id)
        .bind((now + Duration::days(7)).to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn resolve_member_session(
    pool: &SqlitePool,
    workspace_id: &str,
    secret_hash: &str,
) -> Result<Option<TeamMemberRow>, DbError> {
    Ok(sqlx::query_as::<_, TeamMemberRow>(
        "SELECT m.id, m.team_id, m.user_id, m.login, COALESCE(m.display_name, '') AS display_name, \
         m.role, m.active, CAST(m.created_at AS TEXT) AS created_at, CAST(m.updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_sessions s JOIN dxtv_team_members m ON m.id = s.member_id \
         JOIN dxtv_teams t ON m.team_id = t.id JOIN dxtv_team_users u ON m.user_id = u.id \
         WHERE s.secret_hash = ? AND t.workspace_id = ? AND m.active = 1 AND u.active = 1 \
         AND julianday(s.expires_at) > julianday('now')"
    ).bind(secret_hash).bind(workspace_id).fetch_optional(pool).await?)
}

pub async fn delete_member_session(pool: &SqlitePool, secret_hash: &str) -> Result<(), DbError> {
    sqlx::query("DELETE FROM dxtv_team_sessions WHERE secret_hash = ?")
        .bind(secret_hash)
        .execute(pool)
        .await?;
    Ok(())
}
