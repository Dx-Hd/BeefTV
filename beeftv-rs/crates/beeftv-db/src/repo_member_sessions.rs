//! 成员会话绑定到选定团队的成员记录，与网站账号会话各自失效。
use crate::{
    DbError, models::TeamMemberRow, repo_team::SESSION_TTL_DAYS, repo_team_ai::ACTIVE_MEMBER_SQL,
};
use chrono::{Duration, Utc};
use sqlx::SqlitePool;

#[derive(sqlx::FromRow)]
pub struct LegacyMember {
    pub id: String,
    pub password_hash: String,
    pub locked_until: Option<String>,
}

// 早期 Go 邀请码可直接建立团队成员，未给这些成员创建网站账号。
pub async fn legacy_member(
    pool: &SqlitePool,
    workspace: &str,
    team: &str,
    login: &str,
) -> Result<Option<LegacyMember>, DbError> {
    Ok(sqlx::query_as(&format!(
        "SELECT m.id,m.password_hash,CAST(m.locked_until AS TEXT) locked_until
         FROM dxtv_team_members m JOIN dxtv_teams t ON t.id=m.team_id
         LEFT JOIN dxtv_team_users u ON u.id=m.user_id
         WHERE t.workspace_id=? AND m.team_id=? AND m.login=?
           AND COALESCE(m.user_id,'')='' AND {ACTIVE_MEMBER_SQL}"
    ))
    .bind(workspace)
    .bind(team)
    .bind(login.to_lowercase())
    .fetch_optional(pool)
    .await?)
}

pub async fn issue_legacy_member_session(
    pool: &SqlitePool,
    workspace: &str,
    team: &str,
    member: &LegacyMember,
    secret_hash: &str,
) -> Result<Option<TeamMemberRow>, DbError> {
    let now = Utc::now();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = sqlx::query_as::<_,TeamMemberRow>(
        "UPDATE dxtv_team_members SET login_failures=0, locked_until=NULL, updated_at=?
         WHERE id=? AND team_id=? AND COALESCE(user_id,'')='' AND active=1 AND password_hash=?
           AND (locked_until IS NULL OR julianday(locked_until)<=julianday('now'))
           AND EXISTS (SELECT 1 FROM dxtv_teams t WHERE t.id=dxtv_team_members.team_id AND t.workspace_id=?)
         RETURNING id,team_id,'' AS user_id,login,display_name,role,active,
            CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at"
    ).bind(now.to_rfc3339()).bind(&member.id).bind(team).bind(&member.password_hash).bind(workspace)
    .fetch_optional(&mut *tx).await?;
    if row.is_some() {
        sqlx::query("DELETE FROM dxtv_team_sessions WHERE member_id=? AND julianday(expires_at)<=julianday('now')")
            .bind(&member.id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO dxtv_team_sessions (secret_hash,member_id,expires_at,created_at) VALUES (?,?,?,?)")
            .bind(secret_hash).bind(&member.id).bind((now + Duration::days(SESSION_TTL_DAYS)).to_rfc3339())
            .bind(now.to_rfc3339()).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(row)
}

pub async fn resolve_member_session(
    pool: &SqlitePool,
    workspace_id: &str,
    secret_hash: &str,
) -> Result<Option<TeamMemberRow>, DbError> {
    Ok(resolve_member_session_in(&mut *pool.acquire().await?, workspace_id, secret_hash).await?)
}

pub(crate) async fn resolve_member_session_in(
    conn: &mut sqlx::SqliteConnection,
    workspace_id: &str,
    secret_hash: &str,
) -> Result<Option<TeamMemberRow>, sqlx::Error> {
    sqlx::query_as::<_, TeamMemberRow>(&format!(
        "SELECT m.id, m.team_id, COALESCE(m.user_id, '') AS user_id, m.login, COALESCE(m.display_name, '') AS display_name, \
         m.role, m.active, CAST(m.created_at AS TEXT) AS created_at, CAST(m.updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_sessions s JOIN dxtv_team_members m ON m.id = s.member_id \
         JOIN dxtv_teams t ON m.team_id = t.id LEFT JOIN dxtv_team_users u ON m.user_id = u.id \
         WHERE s.secret_hash = ? AND t.workspace_id = ? AND {ACTIVE_MEMBER_SQL} \
         AND julianday(s.expires_at) > julianday('now')"
    )).bind(secret_hash).bind(workspace_id).fetch_optional(conn).await
}

pub async fn delete_member_session(pool: &SqlitePool, secret_hash: &str) -> Result<(), DbError> {
    sqlx::query("DELETE FROM dxtv_team_sessions WHERE secret_hash = ?")
        .bind(secret_hash)
        .execute(pool)
        .await?;
    Ok(())
}
