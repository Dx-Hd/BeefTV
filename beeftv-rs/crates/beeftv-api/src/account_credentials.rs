//! 所有口令登录入口共用锁定、慢哈希验证及失败计数。
use crate::{ApiError, AppState};
use beeftv_core::{AppError, password};
use beeftv_db::{models::TeamUserRow, repo};
use uuid::Uuid;

fn rejected() -> AppError {
    AppError::unauthorized("账号或密码错误")
}

async fn check(
    state: &AppState,
    credential: repo::LoginCredential<'_>,
    locked_until: Option<&str>,
    candidate: &str,
) -> Result<(), ApiError> {
    if repo::login_is_locked(locked_until) {
        return Err(AppError::new(429, "登录失败次数过多，账号已临时锁定，请稍后重试").into());
    }
    let hash = match &credential {
        repo::LoginCredential::Account(user) => user.password_hash.clone(),
        repo::LoginCredential::Member { password_hash, .. } => password_hash.to_string(),
    };
    if candidate.is_empty() {
        return Err(rejected().into());
    }
    let candidate = candidate.to_owned();
    let valid = tokio::task::spawn_blocking(move || password::verify_password(&hash, &candidate))
        .await
        .map_err(AppError::internal)?;
    if !valid {
        repo::record_login_failure(state.db.pool(), credential).await?;
        return Err(rejected().into());
    }
    Ok(())
}

pub(crate) async fn verify_account(
    state: &AppState,
    user: &TeamUserRow,
    candidate: &str,
) -> Result<(), ApiError> {
    if !user.active || user.id.trim().is_empty() {
        return Err(rejected().into());
    }
    check(
        state,
        repo::LoginCredential::Account(user),
        user.locked_until.as_deref(),
        candidate,
    )
    .await
}

pub(crate) async fn account(
    state: &AppState,
    login: &str,
    candidate: &str,
) -> Result<TeamUserRow, ApiError> {
    let user = repo::find_team_user_by_login(state.db.pool(), login)
        .await?
        .ok_or_else(rejected)?;
    verify_account(state, &user, candidate).await?;
    Ok(user)
}

pub(crate) async fn legacy_session(
    state: &AppState,
    team: &str,
    login: &str,
    candidate: &str,
) -> Result<Option<(beeftv_db::models::TeamMemberRow, String)>, ApiError> {
    let Some(member) =
        repo::legacy_member(state.db.pool(), &state.workspace_id, team, login).await?
    else {
        return Ok(None);
    };
    check(
        state,
        repo::LoginCredential::Member {
            id: &member.id,
            password_hash: &member.password_hash,
        },
        member.locked_until.as_deref(),
        candidate,
    )
    .await?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let row = repo::issue_legacy_member_session(
        state.db.pool(),
        &state.workspace_id,
        team,
        &member,
        &password::sha256_hex(&token),
    )
    .await?
    .ok_or_else(rejected)?;
    Ok(Some((row, token)))
}
