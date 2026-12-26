//! 系统管理员身份随授权转移，原始工作区所有者不随身份变化。

use crate::{DbError, models::TeamUserRow};
use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

const PERMISSIONS: &str = "team_system_permissions";

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    for statement in [
        "CREATE TABLE IF NOT EXISTS dxtv_team_groups (
            id TEXT PRIMARY KEY, team_id TEXT NOT NULL, name TEXT NOT NULL,
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        )",
        "CREATE INDEX IF NOT EXISTS idx_dxtv_team_groups_team_id ON dxtv_team_groups(team_id)",
        "CREATE TABLE IF NOT EXISTS dxtv_team_group_members (
            group_id TEXT NOT NULL, member_id TEXT NOT NULL, PRIMARY KEY(group_id, member_id)
        )",
        "CREATE INDEX IF NOT EXISTS idx_dxtv_team_group_members_member_id
            ON dxtv_team_group_members(member_id)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn settings(conn: &mut SqliteConnection) -> Result<Value, DbError> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM system_settings WHERE key=?")
            .bind(PERMISSIONS)
            .fetch_optional(conn)
            .await?;
    match raw {
        Some(value) => serde_json::from_str::<Value>(&value)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| DbError::Conflict("系统权限设置无法读取".into())),
        None => Ok(json!({"grants":{}})),
    }
}

async fn designated(conn: &mut SqliteConnection) -> Result<Option<String>, DbError> {
    let login = std::env::var("CANVAS_SUPER_ADMIN_LOGIN").unwrap_or_default();
    if login.trim().is_empty() {
        return Ok(None);
    }
    Ok(
        sqlx::query_scalar("SELECT id FROM dxtv_team_users WHERE lower(login) = ? AND active = 1")
            .bind(login.trim().to_lowercase())
            .fetch_optional(conn)
            .await?,
    )
}

async fn administrator(
    conn: &mut SqliteConnection,
    cfg: &Value,
) -> Result<Option<String>, DbError> {
    if let Some(id) = designated(conn).await? {
        return Ok(Some(id));
    }
    let configured = cfg["superAdminUserId"].as_str().unwrap_or("");
    Ok(sqlx::query_scalar(
        "SELECT id FROM dxtv_team_users WHERE active=1
         ORDER BY CASE WHEN id=? THEN 0 ELSE 1 END, created_at, id LIMIT 1",
    )
    .bind(configured)
    .fetch_optional(conn)
    .await?)
}

pub async fn is_super_admin(pool: &SqlitePool, user_id: &str) -> Result<bool, DbError> {
    let mut conn = pool.acquire().await?;
    let cfg = settings(&mut conn).await?;
    Ok(administrator(&mut conn, &cfg).await?.as_deref() == Some(user_id))
}

pub async fn grants(pool: &SqlitePool, user_id: &str) -> Result<Vec<String>, DbError> {
    let mut conn = pool.acquire().await?;
    let cfg = settings(&mut conn).await?;
    let grant = &cfg["grants"][user_id];
    if !grant.is_null() {
        return serde_json::from_value(grant.clone())
            .map_err(|_| DbError::Conflict("系统授权记录损坏".into()));
    }
    let old: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM system_settings WHERE key=?")
            .bind(format!("user_permissions:{user_id}"))
            .fetch_optional(&mut *conn)
            .await?;
    match old {
        Some(value) => {
            serde_json::from_str(&value).map_err(|_| DbError::Conflict("系统授权记录损坏".into()))
        }
        None => Ok(Vec::new()),
    }
}

pub(crate) async fn admin_settings(
    conn: &mut SqliteConnection,
    actor: &str,
) -> Result<Value, DbError> {
    let cfg = settings(conn).await?;
    if administrator(conn, &cfg).await?.as_deref() != Some(actor) {
        return Err(DbError::Conflict("管理员身份已变更，请刷新后重试".into()));
    }
    Ok(cfg)
}

async fn save_settings(
    conn: &mut SqliteConnection,
    actor: &str,
    cfg: &Value,
) -> Result<(), DbError> {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO system_settings(key,value_json,updated_by,created_at,updated_at)
         VALUES(?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,
         updated_by=excluded.updated_by,updated_at=excluded.updated_at",
    )
    .bind(PERMISSIONS)
    .bind(cfg.to_string())
    .bind(actor)
    .bind(&now)
    .bind(&now)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_grants(
    pool: &SqlitePool,
    actor: &str,
    user_id: &str,
    grants: &[&str],
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut cfg = admin_settings(&mut tx, actor).await?;
    if actor != user_id {
        if !cfg["grants"].is_null() && !cfg["grants"].is_object() {
            return Err(DbError::Conflict("系统授权记录损坏".into()));
        }
        cfg["grants"][user_id] = json!(grants);
        cfg["superAdminUserId"] = json!(actor);
        save_settings(&mut tx, actor, &cfg).await?;
        sqlx::query("DELETE FROM system_settings WHERE key=?")
            .bind(format!("user_permissions:{user_id}"))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn password_change(
    conn: &mut SqliteConnection,
    id: &str,
    new_hash: &str,
    previous_hash: Option<&str>,
) -> Result<(), DbError> {
    let now = Utc::now().to_rfc3339();
    let changed = sqlx::query(
        "UPDATE dxtv_team_users SET password_hash=?,login_failures=0,locked_until=NULL,updated_at=?
         WHERE id=? AND (? IS NULL OR (active=1 AND password_hash=?))",
    )
    .bind(new_hash)
    .bind(&now)
    .bind(id)
    .bind(previous_hash)
    .bind(previous_hash)
    .execute(&mut *conn)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("账号状态已变化，请重新登录".into()));
    }
    sqlx::query(
        "UPDATE dxtv_team_members SET password_hash=?,login_failures=0,locked_until=NULL,updated_at=?
         WHERE user_id=?"
    ).bind(new_hash).bind(now).bind(id).execute(conn).await?;
    Ok(())
}

pub async fn change_password(
    pool: &SqlitePool,
    id: &str,
    old: &str,
    new: &str,
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    password_change(&mut tx, id, new, Some(old)).await?;
    tx.commit().await?;
    Ok(())
}

/// 验证密码与发放会话之间可能发生重置；签发时在同一个事务里复核账号和成员。
pub async fn issue_session(
    pool: &SqlitePool,
    user: &TeamUserRow,
    member: Option<&str>,
    hash: &str,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let expires = (now + chrono::Duration::days(7)).to_rfc3339();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = if let Some(id) = member {
        sqlx::query(
            "DELETE FROM dxtv_team_sessions WHERE member_id=? AND julianday(expires_at)<=julianday('now')"
        ).bind(id).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO dxtv_team_sessions(secret_hash,member_id,expires_at,created_at)
             SELECT ?,m.id,?,? FROM dxtv_team_members m JOIN dxtv_team_users u ON m.user_id=u.id
             WHERE m.id=? AND m.active=1 AND u.id=? AND u.password_hash=? AND u.active=1
               AND (u.locked_until IS NULL OR julianday(u.locked_until)<=julianday('now'))
               AND (m.locked_until IS NULL OR julianday(m.locked_until)<=julianday('now'))",
        )
        .bind(hash)
        .bind(expires)
        .bind(now.to_rfc3339())
        .bind(id)
        .bind(&user.id)
        .bind(&user.password_hash)
        .execute(&mut *tx)
        .await?
    } else {
        sqlx::query(
            "INSERT INTO dxtv_team_user_sessions(secret_hash,user_id,expires_at,created_at)
             SELECT ?,id,?,? FROM dxtv_team_users WHERE id=? AND password_hash=? AND active=1
               AND (locked_until IS NULL OR julianday(locked_until)<=julianday('now'))",
        )
        .bind(hash)
        .bind(expires)
        .bind(now.to_rfc3339())
        .bind(&user.id)
        .bind(&user.password_hash)
        .execute(&mut *tx)
        .await?
    };
    if result.rows_affected() == 1 {
        sqlx::query("UPDATE dxtv_team_users SET login_failures=0,locked_until=NULL,updated_at=?
            WHERE id=? AND (login_failures<>0 OR locked_until IS NOT NULL)")
            .bind(now.to_rfc3339()).bind(&user.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(result.rows_affected() == 1)
}

pub async fn manage_user(
    pool: &SqlitePool,
    actor: &str,
    id: &str,
    active: Option<bool>,
    new_hash: Option<&str>,
    transfer: bool,
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut cfg = admin_settings(&mut tx, actor).await?;
    let current: bool = sqlx::query_scalar("SELECT active FROM dxtv_team_users WHERE id=?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DbError::NotFound("用户不存在".into()))?;
    if !active.unwrap_or(current) && (actor == id || transfer) {
        return Err(DbError::Conflict("最高管理员必须是启用中的账号".into()));
    }
    if let Some(value) = active {
        sqlx::query("UPDATE dxtv_team_users SET active=?,updated_at=? WHERE id=?")
            .bind(value)
            .bind(Utc::now().to_rfc3339())
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(hash) = new_hash {
        password_change(&mut tx, id, hash, None).await?;
    }
    if active == Some(false) || new_hash.is_some() {
        sqlx::query("DELETE FROM dxtv_team_user_sessions WHERE user_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM dxtv_team_sessions WHERE member_id IN
                     (SELECT id FROM dxtv_team_members WHERE user_id=?)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    if transfer {
        if designated(&mut tx)
            .await?
            .is_some_and(|designated| designated != id)
        {
            return Err(DbError::Conflict(
                "部署配置已指定最高管理员，无法直接转移".into(),
            ));
        }
        cfg["superAdminUserId"] = json!(id);
        save_settings(&mut tx, actor, &cfg).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub team_id: String,
    pub name: String,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct GroupMember {
    pub group_id: String,
    pub member_id: String,
}

pub async fn groups(
    pool: &SqlitePool,
    team: &str,
) -> Result<(Vec<Group>, Vec<GroupMember>), DbError> {
    let mut tx = pool.begin().await?;
    let groups = sqlx::query_as(
        "SELECT id,team_id,name FROM dxtv_team_groups WHERE team_id=? ORDER BY created_at,id",
    )
    .bind(team)
    .fetch_all(&mut *tx)
    .await?;
    let members = sqlx::query_as(
        "SELECT gm.group_id,gm.member_id FROM dxtv_team_group_members gm
         JOIN dxtv_team_groups g ON gm.group_id=g.id
         JOIN dxtv_team_members m ON gm.member_id=m.id AND m.team_id=g.team_id
         WHERE g.team_id=? ORDER BY gm.group_id,gm.member_id",
    )
    .bind(team)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((groups, members))
}

pub async fn create_group(pool: &SqlitePool, team: &str, name: &str) -> Result<Group, DbError> {
    let now = Utc::now().to_rfc3339();
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO dxtv_team_groups(id,team_id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    )
    .bind(&id)
    .bind(team)
    .bind(name)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(Group {
        id,
        team_id: team.into(),
        name: name.into(),
    })
}

pub async fn rename_group(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    name: &str,
) -> Result<(), DbError> {
    let changed =
        sqlx::query("UPDATE dxtv_team_groups SET name=?,updated_at=? WHERE id=? AND team_id=?")
            .bind(name)
            .bind(Utc::now().to_rfc3339())
            .bind(id)
            .bind(team)
            .execute(pool)
            .await?;
    if changed.rows_affected() == 0 {
        return Err(DbError::NotFound("团队分组不存在".into()));
    }
    Ok(())
}

pub async fn delete_group(pool: &SqlitePool, team: &str, id: &str) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let removed = sqlx::query("DELETE FROM dxtv_team_groups WHERE id=? AND team_id=?")
        .bind(id)
        .bind(team)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(DbError::NotFound("团队分组不存在".into()));
    }
    sqlx::query("DELETE FROM dxtv_team_group_members WHERE group_id=?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_group_member(
    pool: &SqlitePool,
    team: &str,
    group: &str,
    member: &str,
    present: bool,
) -> Result<bool, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let matched: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_groups g
          JOIN dxtv_team_members m ON m.team_id=g.team_id
          WHERE g.team_id=? AND g.id=? AND m.id=?)",
    )
    .bind(team)
    .bind(group)
    .bind(member)
    .fetch_one(&mut *tx)
    .await?;
    if !matched {
        return Ok(false);
    }
    let sql = if present {
        "INSERT INTO dxtv_team_group_members(group_id,member_id) VALUES(?,?) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM dxtv_team_group_members WHERE group_id=? AND member_id=?"
    };
    sqlx::query(sql)
        .bind(group)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn update_member(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    role: Option<&str>,
    active: Option<bool>,
) -> Result<bool, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = sqlx::query(
        "UPDATE dxtv_team_members SET role=COALESCE(?,role),active=COALESCE(?,active),updated_at=?
         WHERE team_id=? AND id=? AND role<>'owner'",
    )
    .bind(role)
    .bind(active)
    .bind(Utc::now().to_rfc3339())
    .bind(team)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(false);
    }
    if active == Some(false) {
        sqlx::query("DELETE FROM dxtv_team_sessions WHERE member_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn revoke_invitation(pool: &SqlitePool, team: &str, id: &str) -> Result<(), DbError> {
    let result = sqlx::query(
        "UPDATE dxtv_team_invitations SET revoked_at=COALESCE(revoked_at,?)
         WHERE team_id=? AND id=? AND used_at IS NULL",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(team)
    .bind(id)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(DbError::NotFound("邀请不存在或已使用".into()));
    }
    Ok(())
}
