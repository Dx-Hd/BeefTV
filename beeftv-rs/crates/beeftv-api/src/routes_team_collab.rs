//! 团队账号、团队创建、邀请码加入、成员管理与积分协作路由（1:1 映射 Go `dxtv_*` SQLite 表）。
//!
//! 安全加固：
//! - 密码采用 PBKDF2-HMAC-SHA256 慢哈希与常量时间校验
//! - 会话 token 仅存储 SHA-256 摘要，带 7 天有效期
//! - 连续登录失败 5 次锁定 15 分钟
//! - `team_adjust_credits` 与 `team_add_member` 强制校验 `owner` / `admin` 权限，禁止普通成员越权刷积分或提权 `owner`

use crate::{ok, security, ApiResult, AppState};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use beeftv_core::{password, ApiEnvelope, AppError};
use beeftv_db::{
    models::{TeamRow, TeamUserRow},
    repo, DbError,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

const REGISTRATION_POLICY_KEY: &str = "registration_closed";

pub(crate) fn extract_session_token(headers: &HeaderMap) -> Option<String> {
    security::extract_session_token(headers, true)
}

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

pub(crate) fn session_cookie_header(token: &str, secure: bool) -> Result<HeaderValue, AppError> {
    let sec_attr = if secure { "; Secure" } else { "" };
    let val = format!(
        "{}={token}; HttpOnly; Path=/; SameSite=Lax; Max-Age=604800{sec_attr}",
        security::TEAM_SESSION_COOKIE
    );
    HeaderValue::from_str(&val).map_err(AppError::internal)
}

pub(crate) fn clear_session_cookie_header() -> HeaderValue {
    HeaderValue::from_static("dxtv_team_session=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0")
}

pub(crate) fn ui_team_role(db_role: &str) -> &'static str {
    match db_role.trim() {
        "owner" | "admin" => "admin",
        "viewer" => "viewer",
        _ => "editor",
    }
}

async fn is_registration_closed(state: &AppState) -> bool {
    if !state.security.registration_enabled {
        return true;
    }
    if let Ok(Some(raw)) = repo::get_system_setting(state.db.pool(), REGISTRATION_POLICY_KEY).await
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
    {
        return val
            .get("registrationClosed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }
    false
}

pub(crate) async fn require_super_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<TeamUserRow, AppError> {
    let user = resolve_authed_user(state, headers).await?;
    let is_super = repo::is_first_team_user(state.db.pool(), &user.id)
        .await
        .map_err(AppError::internal)?;
    if !is_super {
        return Err(AppError::forbidden("仅最高管理员可执行该操作"));
    }
    Ok(user)
}

pub(crate) async fn resolve_authed_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<TeamUserRow, AppError> {
    let token =
        extract_session_token(headers).ok_or_else(|| AppError::unauthorized("未登录或会话已失效"))?;
    let secret_hash = password::sha256_hex(&token);
    repo::resolve_team_user_by_session_hash(state.db.pool(), &secret_hash)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::unauthorized("未登录或会话已失效"))
}

pub(crate) async fn team_user_view(state: &AppState, u: &TeamUserRow) -> Value {
    let is_super_admin = repo::is_first_team_user(state.db.pool(), &u.id)
        .await
        .unwrap_or(false);
    let permissions = if is_super_admin {
        json!(["channels", "storage", "points", "agents"])
    } else {
        let key = format!("user_permissions:{}", u.id);
        repo::get_system_setting(state.db.pool(), &key)
            .await
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_array)
            .unwrap_or_else(|| json!([]))
    };
    json!({
        "id": u.id,
        "login": u.login,
        "displayName": u.display_name,
        "active": u.active,
        "isSuperAdmin": is_super_admin,
        "permissions": permissions,
        "createdAt": u.created_at
    })
}

async fn team_detail_view(state: &AppState, team: &TeamRow, current_user_id: &str) -> Result<Value, AppError> {
    let members = repo::list_team_members(state.db.pool(), &team.id)
        .await
        .map_err(AppError::internal)?;
    let my_member = members.iter().find(|m| m.user_id == current_user_id);
    let my_role = ui_team_role(my_member.map(|m| m.role.as_str()).unwrap_or("editor"));
    let my_member_id = my_member.map(|m| m.id.as_str()).unwrap_or("");
    let my_active = my_member.map(|m| m.active).unwrap_or(true);
    let owner_user_id = members
        .iter()
        .find(|m| m.role == "owner")
        .map(|m| m.user_id.as_str())
        .unwrap_or("");
    Ok(json!({
        "id": team.id,
        "teamId": team.id,
        "name": team.name,
        "teamName": team.name,
        "memberId": my_member_id,
        "active": my_active,
        "ownerUserId": owner_user_id,
        "role": my_role,
        "creditBalance": team.credit_balance,
        "memberCount": members.len(),
        "members": members,
        "createdAt": team.created_at,
        "updatedAt": team.updated_at,
    }))
}

async fn user_teams_view(state: &AppState, user_id: &str) -> Result<Vec<Value>, AppError> {
    let teams = repo::list_teams_for_user(state.db.pool(), &state.workspace_id, user_id)
        .await
        .map_err(AppError::internal)?;
    let mut views = Vec::with_capacity(teams.len());
    for t in &teams {
        views.push(team_detail_view(state, t, user_id).await?);
    }
    Ok(views)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterTeamAccountRequest {
    login: String,
    #[serde(default)]
    display_name: String,
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginTeamAccountRequest {
    login: String,
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePasswordRequest {
    old_password: String,
    new_password: String,
}

async fn team_account_register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterTeamAccountRequest>,
) -> Result<Response, crate::ApiError> {
    let existing_users = repo::count_team_users(state.db.pool()).await?;
    if existing_users > 0 && is_registration_closed(&state).await {
        return Err(AppError::forbidden("已关闭公开注册，请联系管理员开通账号").into());
    }

    let login = req.login.trim().to_string();
    if login.is_empty() {
        return Err(AppError::bad_request("账号不能为空").into());
    }
    if req.password.len() < 6 {
        return Err(AppError::bad_request("密码长度至少 6 位").into());
    }
    let display_name = if req.display_name.trim().is_empty() {
        login.clone()
    } else {
        req.display_name.trim().to_string()
    };

    let pw_hash = password::hash_password(&req.password)
        .map_err(|_| AppError::new(500, "密码哈希生成失败"))?;
    let raw_token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
    let token_hash = password::sha256_hex(&raw_token);

    let user = match repo::register_team_user_with_session(
        state.db.pool(),
        login,
        display_name,
        pw_hash,
        token_hash,
    )
    .await
    {
        Ok(u) => u,
        Err(DbError::Conflict(msg)) => return Err(AppError::conflict(msg).into()),
        Err(e) => return Err(e.into()),
    };

    let user_view = team_user_view(&state, &user).await;
    let teams = user_teams_view(&state, &user.id).await?;
    let cookie = session_cookie_header(&raw_token, is_https_request(&headers))?;
    let body = Json(ApiEnvelope::ok(json!({
        "user": user_view,
        "session": raw_token,
        "teams": teams
    })));
    Ok((StatusCode::OK, [(header::SET_COOKIE, cookie)], body).into_response())
}

async fn team_account_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LoginTeamAccountRequest>,
) -> Result<Response, crate::ApiError> {
    let login = req.login.trim();
    if login.is_empty() || req.password.is_empty() {
        return Err(AppError::bad_request("账号和密码不能为空").into());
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
    let raw_token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
    let token_hash = password::sha256_hex(&raw_token);
    repo::create_team_user_session(state.db.pool(), &user.id, &token_hash).await?;

    let user_view = team_user_view(&state, &user).await;
    let teams = user_teams_view(&state, &user.id).await?;
    let cookie = session_cookie_header(&raw_token, is_https_request(&headers))?;
    let body = Json(ApiEnvelope::ok(json!({
        "user": user_view,
        "session": raw_token,
        "teams": teams
    })));
    Ok((StatusCode::OK, [(header::SET_COOKIE, cookie)], body).into_response())
}

async fn team_account_me(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let user_view = team_user_view(&state, &user).await;
    let teams = user_teams_view(&state, &user.id).await?;
    Ok(ok(json!({
        "user": user_view,
        "teams": teams
    })))
}

async fn team_account_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, crate::ApiError> {
    if let Some(token) = extract_session_token(&headers) {
        let token_hash = password::sha256_hex(&token);
        repo::delete_team_user_session(state.db.pool(), &token_hash).await?;
    }
    let body = Json(ApiEnvelope::ok(json!({ "loggedOut": true })));
    Ok((
        StatusCode::OK,
        [(header::SET_COOKIE, clear_session_cookie_header())],
        body,
    )
        .into_response())
}

async fn team_account_change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> ApiResult<Value> {
    if req.new_password.len() < 6 {
        return Err(AppError::bad_request("新密码长度至少 6 位").into());
    }
    let user = resolve_authed_user(&state, &headers).await?;
    if !password::verify_password(&user.password_hash, &req.old_password) {
        return Err(AppError::unauthorized("原密码错误").into());
    }
    let new_hash = password::hash_password(&req.new_password)
        .map_err(|_| AppError::new(500, "密码哈希生成失败"))?;
    repo::update_team_user_password(state.db.pool(), &user.id, &new_hash).await?;
    Ok(ok(json!({ "updated": true })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCollabTeamRequest {
    name: String,
    #[serde(default)]
    initial_credits: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinCollabTeamRequest {
    #[serde(default)]
    invite_code: String,
    #[serde(default)]
    invitation: String,
    #[serde(default)]
    login: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddCollabMemberRequest {
    #[serde(default)]
    login: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    role: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdjustCollabCreditsRequest {
    delta: i64,
    #[serde(default)]
    reason: String,
}

async fn team_list_teams(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let teams = user_teams_view(&state, &user.id).await?;
    Ok(ok(json!({ "teams": teams })))
}

async fn team_create_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateCollabTeamRequest>,
) -> ApiResult<Value> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::bad_request("团队名称不能为空").into());
    }
    let user = resolve_authed_user(&state, &headers).await?;
    let invite_code = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(10)
        .collect::<String>()
        .to_uppercase();
    let invite_hash = password::sha256_hex(&invite_code);
    let team = repo::create_team_with_owner_and_invite(
        state.db.pool(),
        &state.workspace_id,
        name,
        req.initial_credits.max(0),
        &user.id,
        &user.login,
        &user.display_name,
        Some(&invite_hash),
    )
    .await?;
    let mut view = team_detail_view(&state, &team, &user.id).await?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("inviteCode".to_string(), json!(invite_code));
    }
    Ok(ok(json!({ "team": view })))
}

async fn team_join_by_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<JoinCollabTeamRequest>,
) -> Result<Response, crate::ApiError> {
    let raw_code = if !req.invite_code.trim().is_empty() {
        req.invite_code.trim()
    } else {
        req.invitation.trim()
    };
    let code = raw_code.to_uppercase();
    if code.is_empty() {
        return Err(AppError::bad_request("邀请码不能为空").into());
    }

    let (user, issued_token) = if let Ok(existing) = resolve_authed_user(&state, &headers).await {
        let tok = extract_session_token(&headers).unwrap_or_default();
        (existing, Option::<String>::None.or(Some(tok)))
    } else if !req.login.trim().is_empty() && !req.password.is_empty() {
        let login = req.login.trim().to_string();
        if req.password.len() < 6 {
            return Err(AppError::bad_request("密码长度至少 6 位").into());
        }
        let raw_token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
        let token_hash = password::sha256_hex(&raw_token);
        let user = if let Some(existing) = repo::find_team_user_by_login(state.db.pool(), &login).await? {
            if !existing.active || !password::verify_password(&existing.password_hash, &req.password) {
                return Err(AppError::unauthorized("该账号已存在且密码不匹配").into());
            }
            repo::create_team_user_session(state.db.pool(), &existing.id, &token_hash).await?;
            existing
        } else {
            let display_name = if req.display_name.trim().is_empty() {
                login.clone()
            } else {
                req.display_name.trim().to_string()
            };
            let pw_hash = password::hash_password(&req.password)
                .map_err(|_| AppError::new(500, "密码哈希生成失败"))?;
            repo::register_team_user_with_session(
                state.db.pool(),
                login,
                display_name,
                pw_hash,
                token_hash,
            )
            .await?
        };
        (user, Some(raw_token))
    } else {
        return Err(AppError::unauthorized("请先登录或提供成员账号与密码").into());
    };

    let invite_hash = password::sha256_hex(&code);
    let team =
        repo::join_team_by_invite_hash(state.db.pool(), &state.workspace_id, &invite_hash, &user)
            .await?
            .ok_or_else(|| AppError::not_found("邀请码无效或已过期"))?;
    let view = team_detail_view(&state, &team, &user.id).await?;
    let member = repo::find_team_member_by_user(state.db.pool(), &team.id, &user.id)
        .await?
        .map(|m| {
            json!({
                "id": m.id,
                "teamId": m.team_id,
                "login": m.login,
                "displayName": m.display_name,
                "role": ui_team_role(&m.role),
                "active": m.active
            })
        })
        .unwrap_or(Value::Null);
    let session_str = issued_token.unwrap_or_default();
    let body = Json(ApiEnvelope::ok(json!({
        "team": view,
        "member": member,
        "session": session_str
    })));
    if !req.login.trim().is_empty() && !session_str.is_empty() {
        let cookie = session_cookie_header(&session_str, is_https_request(&headers))?;
        Ok((StatusCode::OK, [(header::SET_COOKIE, cookie)], body).into_response())
    } else {
        Ok((StatusCode::OK, body).into_response())
    }
}

async fn require_team_member(
    state: &AppState,
    team_id: &str,
    user_id: &str,
) -> Result<(TeamRow, String), AppError> {
    let team = repo::get_team(state.db.pool(), &state.workspace_id, team_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("团队不存在或无权访问"))?;
    let member = repo::find_team_member_by_user(state.db.pool(), team_id, user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::forbidden("无权访问该团队"))?;
    Ok((team, member.role))
}

async fn team_get_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<String>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let (team, _) = require_team_member(&state, &team_id, &user.id).await?;
    let view = team_detail_view(&state, &team, &user.id).await?;
    Ok(ok(json!({ "team": view })))
}

async fn team_list_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<String>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let _ = require_team_member(&state, &team_id, &user.id).await?;
    let members = repo::list_team_members(state.db.pool(), &team_id).await?;
    Ok(ok(json!({ "members": members })))
}

async fn team_add_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<String>,
    Json(req): Json<AddCollabMemberRequest>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let (_, caller_role) = require_team_member(&state, &team_id, &user.id).await?;
    if !matches!(caller_role.as_str(), "owner" | "admin") {
        return Err(AppError::forbidden("仅团队所有者或管理员可添加成员").into());
    }

    let requested_role = req.role.trim();
    if requested_role == "owner" {
        return Err(AppError::forbidden("禁止通过添加成员接口授予 owner 权限").into());
    }
    let assigned_role = match requested_role {
        "admin" => {
            if caller_role != "owner" {
                return Err(AppError::forbidden("仅团队所有者可授予管理员权限").into());
            }
            "admin"
        }
        _ => "member",
    };

    let login = req.login.trim().to_string();
    let display_name = if req.display_name.trim().is_empty() {
        login.clone()
    } else {
        req.display_name.trim().to_string()
    };
    if display_name.is_empty() {
        return Err(AppError::bad_request("成员账号或昵称不能为空").into());
    }

    let matched = if !login.is_empty() {
        repo::find_team_user_by_login(state.db.pool(), &login).await?
    } else {
        None
    };

    let effective_login = matched
        .as_ref()
        .map(|u| u.login.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if login.is_empty() {
                format!("member-{}", &Uuid::new_v4().simple().to_string()[..8])
            } else {
                login
            }
        });
    let effective_user_id = matched.as_ref().map(|u| u.id.as_str()).unwrap_or("");
    let effective_display = matched
        .as_ref()
        .map(|u| u.display_name.as_str())
        .unwrap_or(&display_name);

    let member = repo::add_team_member_with_user(
        state.db.pool(),
        &team_id,
        effective_user_id,
        &effective_login,
        effective_display,
        assigned_role,
    )
    .await?;
    Ok(ok(json!({ "member": member })))
}

async fn team_remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team_id, member_id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let (_, caller_role) = require_team_member(&state, &team_id, &user.id).await?;
    if !matches!(caller_role.as_str(), "owner" | "admin") {
        return Err(AppError::forbidden("仅团队所有者或管理员可移除成员").into());
    }
    let removed = repo::remove_team_member(state.db.pool(), &team_id, &member_id).await?;
    if !removed {
        return Err(AppError::bad_request("成员不存在或不可移除团队所有者").into());
    }
    Ok(ok(json!({ "id": member_id, "removed": true })))
}

async fn team_adjust_credits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<String>,
    Json(req): Json<AdjustCollabCreditsRequest>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let (_, caller_role) = require_team_member(&state, &team_id, &user.id).await?;
    if !matches!(caller_role.as_str(), "owner" | "admin") {
        return Err(AppError::forbidden("仅团队所有者或管理员可调整积分").into());
    }

    let (team, entry) = match repo::append_team_credit(
        state.db.pool(),
        &state.workspace_id,
        &team_id,
        req.delta,
        &user.id,
        req.reason.clone(),
    )
    .await
    {
        Ok(Some(res)) => res,
        Ok(None) => return Err(AppError::not_found("团队不存在").into()),
        Err(DbError::RevisionConflict { expected, actual }) => {
            return Err(AppError::conflict(format!(
                "团队积分余额不足（需要 {expected}，当前 {actual}）"
            ))
            .into());
        }
        Err(DbError::Conflict(msg)) => return Err(AppError::conflict(msg).into()),
        Err(e) => return Err(e.into()),
    };

    let view = team_detail_view(&state, &team, &user.id).await?;
    Ok(ok(json!({
        "team": view,
        "delta": req.delta,
        "reason": req.reason,
        "balanceAfter": team.credit_balance,
        "eventId": entry.id
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistrationPolicyRequest {
    registration_closed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateInviteRequest {
    #[serde(default)]
    role: String,
    #[serde(default = "default_invite_ttl_hours")]
    ttl_hours: i64,
}

fn default_invite_ttl_hours() -> i64 {
    24
}

async fn get_system_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let super_admin = require_super_admin(&state, &headers).await?;
    let users = repo::list_all_team_users(state.db.pool()).await?;
    let mut views = Vec::with_capacity(users.len());
    for u in &users {
        views.push(team_user_view(&state, u).await);
    }
    let closed = is_registration_closed(&state).await;
    Ok(ok(json!({
        "superAdminUserId": super_admin.id,
        "registrationClosed": closed,
        "users": views
    })))
}

async fn update_registration_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegistrationPolicyRequest>,
) -> ApiResult<Value> {
    let admin = require_super_admin(&state, &headers).await?;
    let val = json!({ "registrationClosed": req.registration_closed }).to_string();
    repo::put_system_setting(state.db.pool(), REGISTRATION_POLICY_KEY, &val, &admin.id).await?;
    Ok(ok(json!({ "registrationClosed": req.registration_closed })))
}

async fn provision_team_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterTeamAccountRequest>,
) -> ApiResult<Value> {
    let _admin = require_super_admin(&state, &headers).await?;
    let login = req.login.trim().to_string();
    if login.is_empty() {
        return Err(AppError::bad_request("账号不能为空").into());
    }
    if req.password.len() < 8 {
        return Err(AppError::bad_request("管理员开通账号初始密码至少 8 位").into());
    }
    let display_name = if req.display_name.trim().is_empty() {
        login.clone()
    } else {
        req.display_name.trim().to_string()
    };
    let pw_hash = password::hash_password(&req.password)
        .map_err(|_| AppError::new(500, "密码哈希生成失败"))?;
    let user = repo::create_team_user_without_session(
        state.db.pool(),
        login,
        display_name,
        pw_hash,
    )
    .await?;
    let view = team_user_view(&state, &user).await;
    Ok(ok(json!({ "user": view })))
}

async fn create_team_invite_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<String>,
    Json(req): Json<CreateInviteRequest>,
) -> ApiResult<Value> {
    let user = resolve_authed_user(&state, &headers).await?;
    let (_, caller_role) = require_team_member(&state, &team_id, &user.id).await?;
    if !matches!(caller_role.as_str(), "owner" | "admin") {
        return Err(AppError::forbidden("仅团队所有者或管理员可生成邀请码").into());
    }
    let role = if req.role.trim() == "admin" && caller_role == "owner" {
        "admin"
    } else {
        "member"
    };
    let invite_code = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(12)
        .collect::<String>()
        .to_uppercase();
    let secret_hash = password::sha256_hex(&invite_code);
    let (_inv_id, expires_at) = repo::create_team_invitation(
        state.db.pool(),
        &team_id,
        &secret_hash,
        role,
        req.ttl_hours,
    )
    .await?;
    Ok(ok(json!({
        "inviteCode": invite_code,
        "role": role,
        "expiresAt": expires_at
    })))
}

// ---------- 前端管理页兼容路由（`/api/team-entry` 与 `/api/teams/*`） ----------

async fn get_team_entry(headers: HeaderMap) -> ApiResult<Value> {
    Ok(ok(json!({
        "enabled": true,
        "pageAvailable": true,
        "secure": is_https_request(&headers),
        "localUrl": "",
        "port": ""
    })))
}

async fn mgmt_list_teams(State(state): State<AppState>) -> ApiResult<Vec<TeamRow>> {
    let items = repo::list_teams(state.db.pool(), &state.workspace_id).await?;
    Ok(ok(items))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MgmtCreateTeamRequest {
    name: String,
    #[serde(default)]
    initial_credits: i64,
}

async fn mgmt_create_team(
    State(state): State<AppState>,
    Json(req): Json<MgmtCreateTeamRequest>,
) -> ApiResult<TeamRow> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::bad_request("团队名称不能为空").into());
    }
    let item = repo::create_team(
        state.db.pool(),
        &state.workspace_id,
        name,
        req.initial_credits.max(0),
    )
    .await?;
    Ok(ok(item))
}

async fn mgmt_list_members(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
) -> ApiResult<Value> {
    let members = repo::list_team_members(state.db.pool(), &team_id).await?;
    Ok(ok(json!(members)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MgmtAddMemberRequest {
    #[serde(default)]
    member_name: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    role: String,
}

async fn mgmt_add_member(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
    Json(req): Json<MgmtAddMemberRequest>,
) -> ApiResult<Value> {
    let display = if !req.member_name.trim().is_empty() {
        req.member_name.trim().to_string()
    } else {
        req.display_name.trim().to_string()
    };
    if display.is_empty() {
        return Err(AppError::bad_request("成员名称不能为空").into());
    }
    let member = repo::add_team_member(state.db.pool(), &team_id, display, req.role).await?;
    Ok(ok(json!(member)))
}

#[derive(Debug, Deserialize)]
struct MgmtUpdateMemberRequest {
    role: Option<String>,
    active: Option<bool>,
}

async fn mgmt_update_member(
    State(state): State<AppState>,
    Path((team_id, member_id)): Path<(String, String)>,
    Json(req): Json<MgmtUpdateMemberRequest>,
) -> ApiResult<Value> {
    let updated = repo::update_team_member_role_or_active(
        state.db.pool(),
        &team_id,
        &member_id,
        req.role.as_deref(),
        req.active,
    )
    .await?
    .ok_or_else(|| AppError::not_found("团队成员不存在"))?;
    Ok(ok(json!(updated)))
}

async fn mgmt_list_invitations(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
) -> ApiResult<Value> {
    let items = repo::list_team_invitations(state.db.pool(), &team_id).await?;
    Ok(ok(json!(items)))
}

#[derive(Debug, Deserialize)]
struct MgmtCreateInvitationRequest {
    #[serde(default)]
    role: String,
    #[serde(default = "default_invite_ttl_hours")]
    hours: i64,
}

async fn mgmt_create_invitation(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
    Json(req): Json<MgmtCreateInvitationRequest>,
) -> ApiResult<Value> {
    let role = if req.role.trim() == "admin" {
        "admin"
    } else {
        "member"
    };
    let code = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(12)
        .collect::<String>()
        .to_uppercase();
    let secret_hash = password::sha256_hex(&code);
    let (inv_id, expires_at) = repo::create_team_invitation(
        state.db.pool(),
        &team_id,
        &secret_hash,
        role,
        req.hours,
    )
    .await?;
    let invitation = json!({
        "id": inv_id,
        "teamId": team_id,
        "role": if req.role.trim().is_empty() { "editor" } else { req.role.trim() },
        "expiresAt": expires_at
    });
    Ok(ok(json!({ "invitation": invitation, "code": code })))
}

async fn mgmt_revoke_invitation(
    State(state): State<AppState>,
    Path((team_id, invitation_id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let revoked = repo::revoke_team_invitation(state.db.pool(), &team_id, &invitation_id).await?;
    Ok(ok(json!({ "revoked": revoked })))
}

async fn mgmt_list_groups() -> ApiResult<Value> {
    Ok(ok(json!({ "groups": [], "members": [] })))
}

async fn mgmt_get_points(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
) -> ApiResult<Value> {
    let team = repo::get_team(state.db.pool(), &state.workspace_id, &team_id)
        .await?
        .ok_or_else(|| AppError::not_found("团队不存在"))?;
    let events = repo::list_team_point_events(state.db.pool(), &team_id).await?;
    Ok(ok(json!({
        "account": {
            "teamId": team.id,
            "balance": team.credit_balance
        },
        "events": events
    })))
}

async fn mgmt_get_points_usage() -> ApiResult<Value> {
    Ok(ok(json!([])))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MgmtGrantPointsRequest {
    amount: i64,
    #[serde(default)]
    note: String,
}

async fn mgmt_grant_points(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
    Json(req): Json<MgmtGrantPointsRequest>,
) -> ApiResult<Value> {
    let (team, _) = repo::append_team_credit(
        state.db.pool(),
        &state.workspace_id,
        &team_id,
        req.amount,
        &state.workspace_id,
        req.note,
    )
    .await?
    .ok_or_else(|| AppError::not_found("团队不存在"))?;
    Ok(ok(json!({
        "account": {
            "teamId": team.id,
            "balance": team.credit_balance
        }
    })))
}

async fn mgmt_adjust_credits_compat(
    State(state): State<AppState>,
    Path(team_id): Path<String>,
    Json(req): Json<AdjustCollabCreditsRequest>,
) -> ApiResult<Value> {
    let (team, ledger) = repo::append_team_credit(
        state.db.pool(),
        &state.workspace_id,
        &team_id,
        req.delta,
        &state.workspace_id,
        req.reason,
    )
    .await?
    .ok_or_else(|| AppError::not_found("团队不存在"))?;
    Ok(ok(json!({ "team": team, "ledger": ledger })))
}

async fn mgmt_generation_costs() -> ApiResult<Value> {
    Ok(ok(json!([])))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/team-entry", get(get_team_entry))
        .route("/teams", get(mgmt_list_teams).post(mgmt_create_team))
        .route(
            "/teams/{id}/members",
            get(mgmt_list_members).post(mgmt_add_member),
        )
        .route(
            "/teams/{id}/members/{member_id}",
            axum::routing::patch(mgmt_update_member),
        )
        .route(
            "/teams/{id}/invitations",
            get(mgmt_list_invitations).post(mgmt_create_invitation),
        )
        .route(
            "/teams/{id}/invitations/{invitation_id}",
            delete(mgmt_revoke_invitation),
        )
        .route("/teams/{id}/groups", get(mgmt_list_groups))
        .route("/teams/{id}/points", get(mgmt_get_points))
        .route("/teams/{id}/points/usage", get(mgmt_get_points_usage))
        .route("/teams/{id}/points/grants", post(mgmt_grant_points))
        .route("/teams/{id}/generation-costs", get(mgmt_generation_costs))
        .route("/teams/{id}/credits", post(mgmt_adjust_credits_compat))
        .route("/team/register", post(team_account_register))
        .route("/team/account/login", post(team_account_login))
        .route("/team/account/me", get(team_account_me))
        .route("/team/account/logout", post(team_account_logout))
        .route("/team/account/password", post(team_account_change_password))
        .route("/team/account/system-permissions", get(get_system_permissions))
        .route(
            "/team/account/system-permissions-policy",
            put(update_registration_policy),
        )
        .route(
            "/team/account/system-permissions/users",
            post(provision_team_user),
        )
        .route("/team/teams", get(team_list_teams).post(team_create_team))
        .route("/team/join", post(team_join_by_code))
        .route("/team/teams/{id}", get(team_get_detail))
        .route("/team/teams/{id}/invites", post(create_team_invite_code))
        .route(
            "/team/teams/{id}/members",
            get(team_list_members).post(team_add_member),
        )
        .route(
            "/team/teams/{id}/members/{member_id}",
            delete(team_remove_member),
        )
        .route("/team/teams/{id}/credits", post(team_adjust_credits))
}
