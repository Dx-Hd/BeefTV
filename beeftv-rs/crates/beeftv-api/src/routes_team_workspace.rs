//! `/team` 独立登录门户（`team.html`）与内嵌团队空间（`TeamMemberPage`）补充兼容路由。

use crate::{
    ApiResult, AppState, ok,
    routes_team_collab::{
        extract_session_token, require_super_admin, resolve_authed_user, team_user_view,
        ui_team_role,
    },
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post, put},
};
use beeftv_core::{AppError, password};
use beeftv_db::{
    models::{TeamMemberRow, TeamRow, TeamUserRow},
    repo, repo_team_admin,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn member_view(m: &TeamMemberRow) -> Value {
    json!({
        "id": m.id,
        "teamId": m.team_id,
        "login": m.login,
        "displayName": m.display_name,
        "role": ui_team_role(&m.role),
        "skillGrantMode": "member",
        "active": m.active
    })
}

pub(crate) async fn issue_member_session(
    state: &AppState,
    member: &TeamMemberRow,
    user: &TeamUserRow,
) -> Result<String, AppError> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let issued = repo_team_admin::issue_session(
        state.db.pool(),
        user,
        Some(&member.id),
        &password::sha256_hex(&token),
    )
    .await
    .map_err(AppError::internal)?;
    if !issued {
        return Err(AppError::unauthorized("账号或成员状态已变化，请重新登录"));
    }
    Ok(token)
}

pub(crate) async fn resolve_active_team_and_member(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(TeamRow, TeamMemberRow), AppError> {
    let token =
        extract_session_token(headers).ok_or_else(|| AppError::unauthorized("请先进入团队"))?;
    let member = repo::resolve_member_session(
        state.db.pool(),
        &state.workspace_id,
        &password::sha256_hex(&token),
    )
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::unauthorized("团队会话已失效，请重新进入团队"))?;
    let team = repo::get_team(state.db.pool(), &state.workspace_id, &member.team_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::forbidden("团队不存在或已无权访问"))?;
    Ok((team, member))
}

async fn scoped_workspace(
    state: &AppState,
    headers: &HeaderMap,
    write: bool,
    admin: bool,
) -> Result<AppState, AppError> {
    let (team, member) = resolve_active_team_and_member(state, headers).await?;
    let permitted = match member.role.as_str() {
        "owner" | "admin" => true,
        "editor" | "member" => !admin,
        "viewer" => !write && !admin,
        _ => false,
    };
    if !permitted {
        return Err(AppError::forbidden("当前团队角色无权执行该操作"));
    }
    // 与 Go 一致，团队文档的 user_id 为团队 ID，不能读写普通工作区。
    Ok(AppState {
        workspace_id: team.id,
        ..state.clone()
    })
}

pub(crate) async fn team_scope(
    state: &AppState,
    headers: &HeaderMap,
    write: bool,
) -> Result<AppState, AppError> {
    scoped_workspace(state, headers, write, false).await
}

pub(crate) async fn team_admin_scope(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<AppState, AppError> {
    scoped_workspace(state, headers, true, true).await
}

#[derive(Debug, Deserialize)]
struct CreateAccountTeamReq {
    name: String,
}

async fn create_account_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateAccountTeamReq>,
) -> ApiResult<Value> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::bad_request("团队名称不能为空").into());
    }
    let user = resolve_authed_user(&state, &headers).await?;
    let team = repo::create_team_with_owner_and_invite(
        state.db.pool(),
        &state.workspace_id,
        name,
        0,
        &user.id,
        &user.login,
        &user.display_name,
        None,
    )
    .await?;
    let member = repo::find_team_member_by_user(state.db.pool(), &team.id, &user.id)
        .await?
        .ok_or_else(|| AppError::new(500, "创建团队成员记录失败"))?;
    let session = issue_member_session(&state, &member, &user).await?;
    Ok(ok(json!({
        "team": { "id": team.id, "name": team.name },
        "member": member_view(&member),
        "session": session
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnterAccountTeamReq {
    team_id: String,
}

async fn enter_account_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnterAccountTeamReq>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let team = repo::get_team(state.db.pool(), &state.workspace_id, req.team_id.trim())
        .await?
        .ok_or_else(|| AppError::not_found("团队不存在"))?;
    let member = repo::find_team_member_by_user(state.db.pool(), &team.id, &user.id)
        .await?
        .filter(|m| m.active)
        .ok_or_else(|| AppError::forbidden("无权进入该团队"))?;
    let session = issue_member_session(&state, &member, &user).await?;
    Ok(ok(json!({
        "member": member_view(&member),
        "session": session
    })))
}

#[derive(Debug, Deserialize)]
struct JoinAccountTeamReq {
    invitation: String,
}

async fn join_account_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<JoinAccountTeamReq>,
) -> ApiResult<Value> {
    let code = req.invitation.trim().to_uppercase();
    if code.is_empty() {
        return Err(AppError::bad_request("邀请码不能为空").into());
    }
    let user = resolve_authed_user(&state, &headers).await?;
    let invite_hash = password::sha256_hex(&code);
    let team =
        repo::join_team_by_invite_hash(state.db.pool(), &state.workspace_id, &invite_hash, &user)
            .await?
            .ok_or_else(|| AppError::not_found("邀请码无效或已过期"))?;
    let member = repo::find_team_member_by_user(state.db.pool(), &team.id, &user.id)
        .await?
        .ok_or_else(|| AppError::new(500, "读取团队成员失败"))?;
    let session = issue_member_session(&state, &member, &user).await?;
    Ok(ok(json!({
        "member": member_view(&member),
        "session": session
    })))
}

#[derive(Debug, Deserialize)]
struct UpdateUserPermissionsReq {
    #[serde(default)]
    permissions: Vec<String>,
}

async fn put_user_system_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(req): Json<UpdateUserPermissionsReq>,
) -> ApiResult<Value> {
    let admin = require_super_admin(&state, &headers).await?;
    let target = repo::get_team_user(state.db.pool(), &user_id)
        .await?
        .ok_or_else(|| AppError::not_found("用户不存在"))?;
    let mut normalized: Vec<String> = req
        .permissions
        .iter()
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let mut allowed = Vec::new();
    for key in ["channels", "storage", "points", "agents"] {
        if normalized.iter().any(|p| p == key) {
            allowed.push(key);
            normalized.retain(|p| p != key);
        }
    }
    if !normalized.is_empty() {
        return Err(AppError::bad_request("存在无效的系统权限").into());
    }
    repo_team_admin::set_grants(state.db.pool(), &admin.id, &target.id, &allowed).await?;
    Ok(ok(json!({ "user": team_user_view(&state, &target).await })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchAdminUserReq {
    active: Option<bool>,
    new_password: Option<String>,
    #[serde(default)]
    transfer_super_admin: bool,
}

async fn patch_admin_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(req): Json<PatchAdminUserReq>,
) -> ApiResult<Value> {
    let admin = require_super_admin(&state, &headers).await?;
    let target = repo::get_team_user(state.db.pool(), &user_id)
        .await?
        .ok_or_else(|| AppError::not_found("用户不存在"))?;
    if (user_id == admin.id && req.active == Some(false))
        || (req.transfer_super_admin && !req.active.unwrap_or(target.active))
    {
        return Err(AppError::bad_request("最高管理员必须是启用中的账号").into());
    }
    let password_hash = if let Some(new_pw) = req.new_password {
        if new_pw.trim().is_empty() || !(12..=72).contains(&new_pw.len()) {
            return Err(AppError::bad_request("新密码长度必须在 12 至 72 字节之间").into());
        }
        Some(password::hash_password(&new_pw).map_err(|_| AppError::new(500, "密码哈希生成失败"))?)
    } else {
        None
    };
    if password_hash.is_none() && req.active.is_none() && !req.transfer_super_admin {
        return Err(AppError::bad_request("没有指定账号变更").into());
    }
    repo_team_admin::manage_user(
        state.db.pool(),
        &admin.id,
        &user_id,
        req.active,
        password_hash.as_deref(),
        req.transfer_super_admin,
    )
    .await?;
    let updated = repo::get_team_user(state.db.pool(), &user_id)
        .await?
        .ok_or_else(|| AppError::not_found("用户不存在"))?;
    Ok(ok(
        json!({ "user": team_user_view(&state, &updated).await }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamMemberLoginReq {
    team_id: String,
    login: String,
    password: String,
}

async fn team_member_login(
    State(state): State<AppState>,
    Json(req): Json<TeamMemberLoginReq>,
) -> ApiResult<Value> {
    let login = req.login.trim();
    if login.is_empty() || req.password.is_empty() || req.team_id.trim().is_empty() {
        return Err(AppError::bad_request("团队编号、账号与密码不能为空").into());
    }
    let user = repo::find_team_user_by_login(state.db.pool(), login)
        .await?
        .filter(|u| u.active)
        .ok_or_else(|| AppError::unauthorized("账号或密码错误"))?;
    if let Some(ref locked_until) = user.locked_until
        && let Ok(ts) = DateTime::parse_from_rfc3339(locked_until)
        && ts.with_timezone(&Utc) > Utc::now()
    {
        return Err(AppError::new(429, "登录失败次数过多，账号已临时锁定，请稍后重试").into());
    }
    if !password::verify_password(&user.password_hash, &req.password) {
        let _ = repo::record_team_login_failure(state.db.pool(), &user.id).await;
        return Err(AppError::unauthorized("账号或密码错误").into());
    }
    let _ = repo::reset_team_login_failures(state.db.pool(), &user.id).await;
    let member = repo::find_team_member_by_user(state.db.pool(), req.team_id.trim(), &user.id)
        .await?
        .filter(|m| m.active)
        .ok_or_else(|| AppError::forbidden("该账号不是指定团队的有效成员"))?;
    let session = issue_member_session(&state, &member, &user).await?;
    Ok(ok(
        json!({ "member": member_view(&member), "session": session }),
    ))
}

async fn team_member_logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    if let Some(token) = extract_session_token(&headers) {
        repo::delete_member_session(state.db.pool(), &password::sha256_hex(&token)).await?;
    }
    Ok(ok(json!({ "loggedOut": true })))
}

async fn team_member_me(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let (_, member) = resolve_active_team_and_member(&state, &headers).await?;
    Ok(ok(member_view(&member)))
}

async fn list_active_team_members(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let (team, _) = resolve_active_team_and_member(&state, &headers).await?;
    let rows = repo::list_team_members(state.db.pool(), &team.id).await?;
    let items: Vec<Value> = rows.iter().map(member_view).collect();
    Ok(ok(json!(items)))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/team/account/teams", post(create_account_team))
        .route("/team/account/enter", post(enter_account_team))
        .route("/team/account/join", post(join_account_team))
        .route(
            "/team/account/system-permissions/{user_id}",
            put(put_user_system_permissions).patch(patch_admin_user),
        )
        .route("/team/login", post(team_member_login))
        .route("/team/logout", post(team_member_logout))
        .route("/team/me", get(team_member_me))
        .route("/team/members", get(list_active_team_members))
}
