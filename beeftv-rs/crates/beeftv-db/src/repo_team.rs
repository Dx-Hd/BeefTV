//! 统一团队账号、团队、成员、邀请码与积分账本仓储（1:1 映射 Go `dxtv_*` 物理表，全事务化）。

use crate::models::{TeamMemberRow, TeamPointEventRow, TeamRow, TeamUserRow};
use crate::DbError;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TeamInvitationRow {
    pub id: String,
    pub team_id: String,
    pub role: String,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
    pub created_at: String,
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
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
         password_hash, COALESCE(active, 1) AS active, \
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

pub async fn get_team_user(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<TeamUserRow>, DbError> {
    let row = sqlx::query_as::<_, TeamUserRow>(
        "SELECT id, login, COALESCE(display_name, '') AS display_name, \
         password_hash, COALESCE(active, 1) AS active, \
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

pub async fn is_first_team_user(pool: &SqlitePool, user_id: &str) -> Result<bool, DbError> {
    let first_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM dxtv_team_users ORDER BY created_at ASC, id ASC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(first_id.as_deref() == Some(user_id))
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

    if let Ok(exp) = DateTime::parse_from_rfc3339(&sess.expires_at)
        && exp.with_timezone(&Utc) <= Utc::now()
    {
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

pub async fn record_team_login_failure(pool: &SqlitePool, user_id: &str) -> Result<(), DbError> {
    let now = Utc::now();
    let current_failures: i64 = sqlx::query_scalar(
        "SELECT COALESCE(login_failures, 0) FROM dxtv_team_users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .unwrap_or(0);
    let next = current_failures + 1;
    let locked_until = if next >= MAX_LOGIN_FAILURES {
        Some((now + Duration::minutes(LOCKOUT_MINUTES)).to_rfc3339())
    } else {
        None
    };
    sqlx::query(
        "UPDATE dxtv_team_users SET login_failures = ?, locked_until = ?, updated_at = ? \
         WHERE id = ?",
    )
    .bind(next)
    .bind(&locked_until)
    .bind(now.to_rfc3339())
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn reset_team_login_failures(pool: &SqlitePool, user_id: &str) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE dxtv_team_users SET login_failures = 0, locked_until = NULL, updated_at = ? \
         WHERE id = ?",
    )
    .bind(now_rfc3339())
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_team_user_password(
    pool: &SqlitePool,
    user_id: &str,
    new_password_hash: &str,
) -> Result<bool, DbError> {
    let res = sqlx::query(
        "UPDATE dxtv_team_users SET password_hash = ?, updated_at = ? WHERE id = ?",
    )
    .bind(new_password_hash)
    .bind(now_rfc3339())
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

// ---------- 团队 / 成员 / 邀请码 / 积分账本 ----------

const TEAM_SELECT: &str = "SELECT t.id, t.workspace_id, COALESCE(t.name, '') AS name, \
    COALESCE(a.balance, 0) AS credit_balance, \
    CAST(t.created_at AS TEXT) AS created_at, CAST(t.updated_at AS TEXT) AS updated_at \
    FROM dxtv_teams t LEFT JOIN dxtv_team_point_accounts a ON a.team_id = t.id";

pub async fn list_teams(pool: &SqlitePool, workspace_id: &str) -> Result<Vec<TeamRow>, DbError> {
    let sql = format!("{TEAM_SELECT} WHERE t.workspace_id = ? ORDER BY t.updated_at DESC");
    let rows = sqlx::query_as::<_, TeamRow>(&sql)
        .bind(workspace_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn list_teams_for_user(
    pool: &SqlitePool,
    workspace_id: &str,
    user_id: &str,
) -> Result<Vec<TeamRow>, DbError> {
    let sql = format!(
        "{TEAM_SELECT} WHERE t.workspace_id = ? \
         AND EXISTS (SELECT 1 FROM dxtv_team_members m WHERE m.team_id = t.id AND m.user_id = ? AND m.active = 1) \
         ORDER BY t.updated_at DESC"
    );
    let rows = sqlx::query_as::<_, TeamRow>(&sql)
        .bind(workspace_id)
        .bind(user_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn get_team(
    pool: &SqlitePool,
    workspace_id: &str,
    id: &str,
) -> Result<Option<TeamRow>, DbError> {
    let sql = format!("{TEAM_SELECT} WHERE t.id = ? AND t.workspace_id = ?");
    let row = sqlx::query_as::<_, TeamRow>(&sql)
        .bind(id)
        .bind(workspace_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn create_team(
    pool: &SqlitePool,
    workspace_id: &str,
    name: String,
    initial_credits: i64,
) -> Result<TeamRow, DbError> {
    create_team_with_owner_and_invite(
        pool,
        workspace_id,
        name,
        initial_credits,
        "",
        "owner",
        "Workspace Owner",
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn create_team_with_owner_and_invite(
    pool: &SqlitePool,
    workspace_id: &str,
    name: String,
    initial_credits: i64,
    owner_user_id: &str,
    owner_login: &str,
    owner_display_name: &str,
    invite_secret_hash: Option<&str>,
) -> Result<TeamRow, DbError> {
    let mut tx = pool.begin().await?;
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let balance = initial_credits.max(0);
    let team_id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO dxtv_teams (id, workspace_id, name, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&team_id)
    .bind(workspace_id)
    .bind(&name)
    .bind(&now_str)
    .bind(&now_str)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO dxtv_team_point_accounts (team_id, balance, updated_at) VALUES (?, ?, ?)",
    )
    .bind(&team_id)
    .bind(balance)
    .bind(&now_str)
    .execute(&mut *tx)
    .await?;

    let member_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO dxtv_team_members \
         (id, team_id, user_id, login, display_name, password_hash, role, active, login_failures, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, '', 'owner', 1, 0, ?, ?)",
    )
    .bind(&member_id)
    .bind(&team_id)
    .bind(owner_user_id)
    .bind(owner_login)
    .bind(owner_display_name)
    .bind(&now_str)
    .bind(&now_str)
    .execute(&mut *tx)
    .await?;

    if let Some(inv_hash) = invite_secret_hash {
        let expires = (now + Duration::days(30)).to_rfc3339();
        sqlx::query(
            "INSERT INTO dxtv_team_invitations \
             (id, team_id, secret_hash, role, expires_at, created_at) \
             VALUES (?, ?, ?, 'member', ?, ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&team_id)
        .bind(inv_hash)
        .bind(&expires)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(TeamRow {
        id: team_id,
        workspace_id: workspace_id.to_string(),
        name,
        credit_balance: balance,
        created_at: now_str.clone(),
        updated_at: now_str,
    })
}

pub async fn list_team_members(
    pool: &SqlitePool,
    team_id: &str,
) -> Result<Vec<TeamMemberRow>, DbError> {
    let rows = sqlx::query_as::<_, TeamMemberRow>(
        "SELECT id, team_id, COALESCE(user_id, '') AS user_id, login, \
         COALESCE(display_name, '') AS display_name, role, COALESCE(active, 1) AS active, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_members WHERE team_id = ? AND active = 1 ORDER BY created_at ASC",
    )
    .bind(team_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn find_team_member_by_user(
    pool: &SqlitePool,
    team_id: &str,
    user_id: &str,
) -> Result<Option<TeamMemberRow>, DbError> {
    let row = sqlx::query_as::<_, TeamMemberRow>(
        "SELECT id, team_id, COALESCE(user_id, '') AS user_id, login, \
         COALESCE(display_name, '') AS display_name, role, COALESCE(active, 1) AS active, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_members WHERE team_id = ? AND user_id = ? AND active = 1 LIMIT 1",
    )
    .bind(team_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn add_team_member(
    pool: &SqlitePool,
    team_id: &str,
    member_name: String,
    role: String,
) -> Result<TeamMemberRow, DbError> {
    let login = format!("member-{}", &Uuid::new_v4().simple().to_string()[..8]);
    add_team_member_with_user(pool, team_id, "", &login, &member_name, &role).await
}

pub async fn add_team_member_with_user(
    pool: &SqlitePool,
    team_id: &str,
    user_id: &str,
    login: &str,
    display_name: &str,
    role: &str,
) -> Result<TeamMemberRow, DbError> {
    let now = now_rfc3339();
    let row = TeamMemberRow {
        id: Uuid::new_v4().to_string(),
        team_id: team_id.to_string(),
        user_id: user_id.to_string(),
        login: login.to_string(),
        display_name: display_name.to_string(),
        role: if role.trim().is_empty() {
            "member".to_string()
        } else {
            role.trim().to_string()
        },
        active: true,
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO dxtv_team_members \
         (id, team_id, user_id, login, display_name, password_hash, role, active, login_failures, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, '', ?, 1, 0, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.team_id)
    .bind(&row.user_id)
    .bind(&row.login)
    .bind(&row.display_name)
    .bind(&row.role)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn remove_team_member(
    pool: &SqlitePool,
    team_id: &str,
    member_id: &str,
) -> Result<bool, DbError> {
    let res = sqlx::query(
        "DELETE FROM dxtv_team_members WHERE id = ? AND team_id = ? AND role != 'owner'",
    )
    .bind(member_id)
    .bind(team_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn join_team_by_invite_hash(
    pool: &SqlitePool,
    workspace_id: &str,
    invite_secret_hash: &str,
    user: &TeamUserRow,
) -> Result<Option<TeamRow>, DbError> {
    #[derive(sqlx::FromRow)]
    struct InviteRow {
        id: String,
        team_id: String,
        role: String,
        expires_at: String,
        revoked_at: Option<String>,
    }

    let mut tx = pool.begin().await?;
    let Some(invite) = sqlx::query_as::<_, InviteRow>(
        "SELECT id, team_id, role, CAST(expires_at AS TEXT) AS expires_at, \
         CAST(revoked_at AS TEXT) AS revoked_at \
         FROM dxtv_team_invitations WHERE secret_hash = ? AND used_at IS NULL \
         AND team_id IN (SELECT id FROM dxtv_teams WHERE workspace_id = ?) LIMIT 1",
    )
    .bind(invite_secret_hash)
    .bind(workspace_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };

    if invite.revoked_at.is_some() {
        return Ok(None);
    }
    if !DateTime::parse_from_rfc3339(&invite.expires_at).is_ok_and(|exp| exp > Utc::now()) {
        return Ok(None);
    }

    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM dxtv_team_members WHERE team_id = ? AND user_id = ? AND active = 1 LIMIT 1",
    )
    .bind(&invite.team_id)
    .bind(&user.id)
    .fetch_optional(&mut *tx)
    .await?;

    let now_str = now_rfc3339();
    if existing.is_none() {
        let safe_role = invitation_role(&invite.role)?;
        sqlx::query(
            "INSERT INTO dxtv_team_members \
             (id, team_id, user_id, login, display_name, password_hash, role, active, login_failures, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, '', ?, 1, 0, ?, ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&invite.team_id)
        .bind(&user.id)
        .bind(&user.login)
        .bind(&user.display_name)
        .bind(safe_role)
        .bind(&now_str)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("UPDATE dxtv_team_invitations SET used_at = ? WHERE id = ?")
        .bind(&now_str)
        .bind(&invite.id)
        .execute(&mut *tx)
        .await?;

    let sql = format!("{TEAM_SELECT} WHERE t.id = ? AND t.workspace_id = ?");
    let team = sqlx::query_as::<_, TeamRow>(&sql)
        .bind(&invite.team_id)
        .bind(workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(team)
}

pub const MAX_POINTS: i64 = 9_007_199_254_740_991;

pub struct TeamCreditChange<'a> {
    pub operation_id: &'a str,
    pub actor_id: &'a str,
    pub delta: i64,
    pub note: &'a str,
    pub expected_balance: Option<i64>,
}

impl TeamCreditChange<'_> {
    pub fn valid(&self) -> bool {
        !self.actor_id.trim().is_empty()
            && !self.operation_id.trim().is_empty()
            && self.operation_id.len() <= 128
            && !self.operation_id.chars().any(char::is_control)
            && self.note.chars().count() <= 200
            && !self.note.chars().any(char::is_control)
            && self.delta != 0
            && (-MAX_POINTS..=MAX_POINTS).contains(&self.delta)
            && self.expected_balance.is_none_or(|n| (0..=MAX_POINTS).contains(&n))
    }
}

pub async fn append_team_credit(
    pool: &SqlitePool,
    workspace_id: &str,
    team_id: &str,
    change: TeamCreditChange<'_>,
) -> Result<Option<(TeamRow, TeamPointEventRow)>, DbError> {
    if !change.valid() {
        return Err(DbError::Conflict("积分变更请求无效".into()));
    }
    let TeamCreditChange { operation_id, actor_id, delta, note, expected_balance } = change;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let sql = format!("{TEAM_SELECT} WHERE t.id = ? AND t.workspace_id = ? AND a.team_id IS NOT NULL");
    let Some(mut team) = sqlx::query_as::<_, TeamRow>(&sql)
        .bind(team_id)
        .bind(workspace_id)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(None);
    };

    // 回执丢失后的重发仍携带旧余额。先核对同一操作号的原始意图，再核对首次写入的余额。
    let kind = if delta > 0 { "grant" } else { "deduct" };
    if let Some(existing) = sqlx::query_as::<_, TeamPointEventRow>(
        "SELECT id, team_id, operation_id, actor_id, COALESCE(member_id,'') member_id,
         kind, amount, COALESCE(note,'') note, CAST(created_at AS TEXT) created_at
         FROM dxtv_team_point_events WHERE team_id=? AND operation_id=?",
    ).bind(team_id).bind(operation_id).fetch_optional(&mut *tx).await? {
        if existing.actor_id != actor_id || existing.amount != delta || existing.kind != kind || existing.note != note {
            return Err(DbError::Conflict("该操作编号已用于其他积分变更".into()));
        }
        tx.commit().await?;
        return Ok(Some((team, existing)));
    }
    crate::repo_team_ledger::reconcile_for_grant(&mut tx,team_id).await?;
    let actual:i64 = sqlx::query_scalar("SELECT balance FROM dxtv_team_point_accounts WHERE team_id=?")
        .bind(team_id).fetch_one(&mut *tx).await?;
    if let Some(expected) = expected_balance && expected != actual {
        return Err(DbError::RevisionConflict { expected, actual });
    }
    let next_balance = actual.checked_add(delta).filter(|n| (0..=MAX_POINTS).contains(n))
        .ok_or_else(|| DbError::Conflict("团队积分不足或余额超出范围".into()))?;
    if delta>0 && !crate::repo_team_ledger::fits_balance(&mut tx,team_id,next_balance).await? {
        return Err(DbError::Conflict("团队余额与待结算积分合计超出范围".into()));
    }

    let now = now_rfc3339();
    team.credit_balance = next_balance;
    team.updated_at = now.clone();

    sqlx::query(
        "UPDATE dxtv_team_point_accounts SET balance = ?, updated_at = ? WHERE team_id = ?",
    )
    .bind(next_balance)
    .bind(&now)
    .bind(team_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query("UPDATE dxtv_teams SET updated_at = ? WHERE id = ?")
        .bind(&now)
        .bind(team_id)
        .execute(&mut *tx)
        .await?;

    let entry = TeamPointEventRow {
        id: Uuid::new_v4().to_string(),
        team_id: team_id.to_string(),
        operation_id: operation_id.to_string(),
        actor_id: actor_id.to_string(),
        member_id: String::new(),
        kind: kind.to_string(),
        amount: delta,
        note: note.to_string(),
        created_at: now,
    };

    sqlx::query(
        "INSERT INTO dxtv_team_point_events \
         (id, team_id, operation_id, actor_id, member_id, kind, amount, note, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&entry.id)
    .bind(&entry.team_id)
    .bind(&entry.operation_id)
    .bind(&entry.actor_id)
    .bind(&entry.member_id)
    .bind(&entry.kind)
    .bind(entry.amount)
    .bind(&entry.note)
    .bind(&entry.created_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some((team, entry)))
}

pub async fn list_all_team_users(pool: &SqlitePool) -> Result<Vec<TeamUserRow>, DbError> {
    let rows = sqlx::query_as::<_, TeamUserRow>(
        "SELECT id, login, COALESCE(display_name, '') AS display_name, password_hash, \
         COALESCE(active, 1) AS active, COALESCE(login_failures, 0) AS login_failures, \
         CAST(locked_until AS TEXT) AS locked_until, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_users ORDER BY created_at ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_team_user_without_session(
    pool: &SqlitePool,
    login: String,
    display_name: String,
    password_hash: String,
) -> Result<TeamUserRow, DbError> {
    let exists: Option<String> =
        sqlx::query_scalar("SELECT id FROM dxtv_team_users WHERE LOWER(login) = LOWER(?) LIMIT 1")
            .bind(&login)
            .fetch_optional(pool)
            .await?;
    if exists.is_some() {
        return Err(DbError::Conflict("该账号已存在".to_string()));
    }
    let now_str = now_rfc3339();
    let user = TeamUserRow {
        id: Uuid::new_v4().to_string(),
        login,
        display_name,
        password_hash,
        active: true,
        login_failures: 0,
        locked_until: None,
        created_at: now_str.clone(),
        updated_at: now_str,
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
    .execute(pool)
    .await?;
    Ok(user)
}

fn invitation_role(role: &str) -> Result<&'static str, DbError> {
    match role {
        "admin" => Ok("admin"),
        "viewer" => Ok("viewer"),
        "member" | "editor" => Ok("member"),
        _ => Err(DbError::Conflict("邀请的成员角色无效".into())),
    }
}

pub async fn create_team_invitation(
    pool: &SqlitePool,
    team_id: &str,
    secret_hash: &str,
    role: &str,
    ttl_hours: i64,
) -> Result<(String, String), DbError> {
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let expires = (now + Duration::hours(ttl_hours.clamp(1, 720))).to_rfc3339();
    let id = Uuid::new_v4().to_string();
    let safe_role = invitation_role(role)?;
    sqlx::query(
        "INSERT INTO dxtv_team_invitations \
         (id, team_id, secret_hash, role, expires_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(team_id)
    .bind(secret_hash)
    .bind(safe_role)
    .bind(&expires)
    .bind(&now_str)
    .execute(pool)
    .await?;
    Ok((id, expires))
}

pub async fn list_team_invitations(
    pool: &SqlitePool,
    team_id: &str,
) -> Result<Vec<TeamInvitationRow>, DbError> {
    let rows = sqlx::query_as::<_, TeamInvitationRow>(
        "SELECT id, team_id, role, CAST(expires_at AS TEXT) AS expires_at, \
         CAST(used_at AS TEXT) AS used_at, CAST(revoked_at AS TEXT) AS revoked_at, \
         CAST(created_at AS TEXT) AS created_at \
         FROM dxtv_team_invitations WHERE team_id = ? ORDER BY created_at DESC LIMIT 100",
    )
    .bind(team_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn revoke_team_invitation(
    pool: &SqlitePool,
    team_id: &str,
    invitation_id: &str,
) -> Result<bool, DbError> {
    let now_str = now_rfc3339();
    let res = sqlx::query(
        "UPDATE dxtv_team_invitations SET revoked_at = ? WHERE id = ? AND team_id = ? AND revoked_at IS NULL",
    )
    .bind(&now_str)
    .bind(invitation_id)
    .bind(team_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_team_point_events(
    pool: &SqlitePool,
    team_id: &str,
) -> Result<Vec<TeamPointEventRow>, DbError> {
    let rows = sqlx::query_as::<_, TeamPointEventRow>(
        "SELECT id, team_id, operation_id, actor_id, COALESCE(member_id, '') AS member_id, \
         kind, amount, COALESCE(note, '') AS note, CAST(created_at AS TEXT) AS created_at \
         FROM dxtv_team_point_events WHERE team_id = ? ORDER BY created_at DESC LIMIT 200",
    )
    .bind(team_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn update_team_member_role_or_active(
    pool: &SqlitePool,
    team_id: &str,
    member_id: &str,
    role: Option<&str>,
    active: Option<bool>,
) -> Result<Option<TeamMemberRow>, DbError> {
    let now_str = now_rfc3339();
    if let Some(r) = role {
        let safe_role = match r.trim() {
            "admin" => "admin",
            "viewer" => "viewer",
            _ => "editor",
        };
        sqlx::query(
            "UPDATE dxtv_team_members SET role = ?, updated_at = ? WHERE id = ? AND team_id = ? AND role != 'owner'",
        )
        .bind(safe_role)
        .bind(&now_str)
        .bind(member_id)
        .bind(team_id)
        .execute(pool)
        .await?;
    }
    if let Some(is_active) = active {
        sqlx::query(
            "UPDATE dxtv_team_members SET active = ?, updated_at = ? WHERE id = ? AND team_id = ? AND role != 'owner'",
        )
        .bind(i64::from(is_active))
        .bind(&now_str)
        .bind(member_id)
        .bind(team_id)
        .execute(pool)
        .await?;
    }
    let row = sqlx::query_as::<_, TeamMemberRow>(
        "SELECT id, team_id, COALESCE(user_id, '') AS user_id, login, \
         COALESCE(display_name, '') AS display_name, role, COALESCE(active, 1) AS active, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM dxtv_team_members WHERE id = ? AND team_id = ? LIMIT 1",
    )
    .bind(member_id)
    .bind(team_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn update_team_user_active(
    pool: &SqlitePool,
    user_id: &str,
    active: bool,
) -> Result<Option<TeamUserRow>, DbError> {
    let now_str = now_rfc3339();
    sqlx::query("UPDATE dxtv_team_users SET active = ?, updated_at = ? WHERE id = ?")
        .bind(i64::from(active))
        .bind(&now_str)
        .bind(user_id)
        .execute(pool)
        .await?;
    if !active {
        sqlx::query("DELETE FROM dxtv_team_user_sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(pool)
            .await?;
        sqlx::query("DELETE FROM dxtv_team_sessions WHERE member_id IN (SELECT id FROM dxtv_team_members WHERE user_id = ?)")
            .bind(user_id)
            .execute(pool)
            .await?;
    }
    get_team_user(pool, user_id).await
}
