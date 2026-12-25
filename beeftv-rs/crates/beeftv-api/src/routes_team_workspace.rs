//! `/team` 独立登录门户（`team.html`）与内嵌团队空间（`TeamMemberPage`）补充兼容路由。

use crate::{
    ok,
    routes_team_collab::{
        clear_session_cookie_header, extract_session_token, is_https_request, require_super_admin,
        resolve_authed_user, session_cookie_header, team_user_view, ui_team_role,
    },
    ApiResult, AppState,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use beeftv_core::{password, ApiEnvelope, AppError};
use beeftv_db::{
    models::{TeamMemberRow, TeamRow},
    repo::{self, CreateProjectInput},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

fn member_view(m: &TeamMemberRow) -> Value {
    json!({
        "id": m.id,
        "teamId": m.team_id,
        "login": m.login,
        "displayName": m.display_name,
        "role": ui_team_role(&m.role),
        "active": m.active
    })
}

async fn resolve_active_team_and_member(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(TeamRow, TeamMemberRow), AppError> {
    let user = resolve_authed_user(state, headers).await?;
    let teams = repo::list_teams_for_user(state.db.pool(), &state.workspace_id, &user.id)
        .await
        .map_err(AppError::internal)?;
    let team = teams
        .into_iter()
        .next()
        .ok_or_else(|| AppError::not_found("当前账号尚未加入任何团队"))?;
    let member = repo::find_team_member_by_user(state.db.pool(), &team.id, &user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::forbidden("当前账号不是该团队成员"))?;
    if !member.active {
        return Err(AppError::forbidden("你的团队成员权限已被停用"));
    }
    Ok((team, member))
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
    let session = extract_session_token(&headers).unwrap_or_default();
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
    let session = extract_session_token(&headers).unwrap_or_default();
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
    let session = extract_session_token(&headers).unwrap_or_default();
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
    let filtered: Vec<String> = req
        .permissions
        .into_iter()
        .filter(|p| matches!(p.as_str(), "channels" | "storage" | "points" | "agents"))
        .collect();
    let key = format!("user_permissions:{}", target.id);
    repo::put_system_setting(
        state.db.pool(),
        &key,
        &serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".to_string()),
        &admin.id,
    )
    .await?;
    Ok(ok(json!({ "user": team_user_view(&state, &target).await })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchAdminUserReq {
    active: Option<bool>,
    new_password: Option<String>,
}

async fn patch_admin_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(req): Json<PatchAdminUserReq>,
) -> ApiResult<Value> {
    let admin = require_super_admin(&state, &headers).await?;
    if let Some(ref new_pw) = req.new_password {
        if new_pw.len() < 8 {
            return Err(AppError::bad_request("重置密码长度至少 8 位").into());
        }
        let pw_hash =
            password::hash_password(new_pw).map_err(|_| AppError::new(500, "密码哈希生成失败"))?;
        repo::update_team_user_password(state.db.pool(), &user_id, &pw_hash).await?;
    }
    if let Some(active) = req.active {
        if !active && user_id == admin.id {
            return Err(AppError::bad_request("不能停用当前最高管理员账号").into());
        }
        repo::update_team_user_active(state.db.pool(), &user_id, active).await?;
    }
    let updated = repo::get_team_user(state.db.pool(), &user_id)
        .await?
        .ok_or_else(|| AppError::not_found("用户不存在"))?;
    Ok(ok(json!({ "user": team_user_view(&state, &updated).await })))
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
    headers: HeaderMap,
    Json(req): Json<TeamMemberLoginReq>,
) -> Result<Response, crate::ApiError> {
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
    let raw_token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
    let token_hash = password::sha256_hex(&raw_token);
    repo::create_team_user_session(state.db.pool(), &user.id, &token_hash).await?;
    let cookie = session_cookie_header(&raw_token, is_https_request(&headers))?;
    let body = Json(ApiEnvelope::ok(json!({
        "member": member_view(&member),
        "session": raw_token
    })));
    Ok((StatusCode::OK, [(header::SET_COOKIE, cookie)], body).into_response())
}

async fn team_member_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, crate::ApiError> {
    if let Some(token) = extract_session_token(&headers) {
        let token_hash = password::sha256_hex(&token);
        let _ = repo::delete_team_user_session(state.db.pool(), &token_hash).await;
    }
    let body = Json(ApiEnvelope::ok(json!({ "loggedOut": true })));
    Ok((
        StatusCode::OK,
        [(header::SET_COOKIE, clear_session_cookie_header())],
        body,
    )
        .into_response())
}

async fn team_member_me(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let (_, member) = resolve_active_team_and_member(&state, &headers).await?;
    Ok(ok(member_view(&member)))
}

async fn team_dashboard_points(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let (team, _) = resolve_active_team_and_member(&state, &headers).await?;
    let events = repo::list_team_point_events(state.db.pool(), &team.id).await?;
    Ok(ok(json!({
        "account": { "teamId": team.id, "balance": team.credit_balance },
        "events": events
    })))
}

async fn empty_array(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    Ok(ok(json!([])))
}

async fn team_generation_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    Ok(ok(json!({
        "batch": true,
        "advancedAudio": true,
        "advancedImage": true
    })))
}

async fn list_team_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    let projects = repo::list_projects(state.db.pool(), &state.workspace_id, 200).await?;
    let canvases = repo::list_canvas_projects(state.db.pool(), &state.workspace_id, 500).await?;
    let items: Vec<Value> = projects
        .into_iter()
        .map(|p| {
            let count = canvases.iter().filter(|c| c.project_id == p.id).count();
            json!({
                "id": p.id,
                "name": p.name,
                "status": if p.status == "archived" { "archived" } else { "active" },
                "revision": p.revision,
                "canvasCount": count
            })
        })
        .collect();
    Ok(ok(json!(items)))
}

#[derive(Debug, Deserialize)]
struct NameReq {
    name: String,
}

async fn create_team_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<NameReq>,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::bad_request("项目名称不能为空").into());
    }
    let p = repo::create_project(
        state.db.pool(),
        &state.workspace_id,
        CreateProjectInput {
            name,
            project_type: "short_drama".to_string(),
            aspect_ratio: "16:9".to_string(),
            source_type: "original".to_string(),
            description: String::new(),
            folder_id: String::new(),
            cover_resource_id: String::new(),
            style_preset_id: String::new(),
            style_profile_json: "{}".to_string(),
        },
    )
    .await?;
    Ok(ok(json!({
        "id": p.id,
        "name": p.name,
        "status": "active",
        "revision": p.revision,
        "canvasCount": 0
    })))
}

async fn list_team_canvases(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    let rows = repo::list_canvas_projects(state.db.pool(), &state.workspace_id, 200).await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|c| {
            json!({
                "id": c.id,
                "title": c.title,
                "projectId": c.project_id,
                "revision": c.revision
            })
        })
        .collect();
    Ok(ok(json!(items)))
}

#[derive(Debug, Deserialize)]
struct CreateTeamCanvasDoc {
    id: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    nodes: Value,
    #[serde(default)]
    connections: Value,
}

#[derive(Debug, Deserialize)]
struct CreateTeamCanvasReq {
    document: CreateTeamCanvasDoc,
}

async fn create_team_canvas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateTeamCanvasReq>,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    let payload = json!({
        "nodes": if req.document.nodes.is_array() { req.document.nodes } else { json!([]) },
        "connections": if req.document.connections.is_array() { req.document.connections } else { json!([]) }
    });
    let row = repo::create_canvas_project(
        state.db.pool(),
        &state.workspace_id,
        req.document.id,
        req.document.title,
        payload.to_string(),
        String::new(),
        String::new(),
    )
    .await?;
    Ok(ok(json!({
        "id": row.id,
        "title": row.title,
        "revision": row.revision
    })))
}

async fn get_team_canvas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    let row = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("画布不存在"))?;
    let parsed: Value = serde_json::from_str(&row.payload_json).unwrap_or_else(|_| json!({}));
    Ok(ok(json!({
        "id": row.id,
        "title": row.title,
        "projectId": row.project_id,
        "revision": row.revision,
        "nodes": parsed.get("nodes").cloned().unwrap_or_else(|| json!([])),
        "connections": parsed.get("connections").cloned().unwrap_or_else(|| json!([]))
    })))
}

async fn get_team_canvas_revision(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let _ = resolve_authed_user(&state, &headers).await?;
    let row = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("画布不存在"))?;
    Ok(ok(json!({ "revision": row.revision })))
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

async fn list_active_team_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let _ = resolve_active_team_and_member(&state, &headers).await?;
    Ok(ok(json!({ "groups": [], "members": [] })))
}

async fn list_active_team_invitations(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let (team, _) = resolve_active_team_and_member(&state, &headers).await?;
    let rows = repo::list_team_invitations(state.db.pool(), &team.id).await?;
    Ok(ok(json!(rows)))
}

#[derive(Debug, Deserialize)]
struct MemberInviteReq {
    #[serde(default)]
    role: String,
    #[serde(default = "default_hours")]
    hours: i64,
}

fn default_hours() -> i64 {
    24
}

async fn create_active_team_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MemberInviteReq>,
) -> ApiResult<Value> {
    let (team, caller) = resolve_active_team_and_member(&state, &headers).await?;
    if !matches!(caller.role.as_str(), "owner" | "admin") {
        return Err(AppError::forbidden("仅团队管理员可生成邀请码").into());
    }
    let db_role = if req.role.trim() == "admin" {
        "admin"
    } else if req.role.trim() == "viewer" {
        "viewer"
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
    let (inv_id, expires_at) =
        repo::create_team_invitation(state.db.pool(), &team.id, &secret_hash, db_role, req.hours)
            .await?;
    Ok(ok(json!({
        "invitation": {
            "id": inv_id,
            "teamId": team.id,
            "role": ui_team_role(db_role),
            "expiresAt": expires_at
        },
        "code": code
    })))
}

async fn revoke_active_team_invitation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(inv_id): Path<String>,
) -> ApiResult<Value> {
    let (team, caller) = resolve_active_team_and_member(&state, &headers).await?;
    if !matches!(caller.role.as_str(), "owner" | "admin") {
        return Err(AppError::forbidden("仅团队管理员可撤销邀请码").into());
    }
    let revoked = repo::revoke_team_invitation(state.db.pool(), &team.id, &inv_id).await?;
    Ok(ok(json!({ "revoked": revoked })))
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
        .route("/team/points", get(team_dashboard_points))
        .route("/team/points/usage", get(empty_array))
        .route("/team/point-rates", get(empty_array))
        .route("/team/image-point-rates", get(empty_array))
        .route("/team/audio-point-rates", get(empty_array))
        .route(
            "/team/generation/capabilities",
            get(team_generation_capabilities),
        )
        .route(
            "/team/projects",
            get(list_team_projects).post(create_team_project),
        )
        .route(
            "/team/canvases",
            get(list_team_canvases).post(create_team_canvas),
        )
        .route("/team/canvases/{id}", get(get_team_canvas))
        .route(
            "/team/canvases/{id}/revision",
            get(get_team_canvas_revision),
        )
        .route("/team/assets", get(empty_array))
        .route("/team/resources", get(empty_array))
        .route("/team/members", get(list_active_team_members))
        .route("/team/groups", get(list_active_team_groups))
        .route(
            "/team/invitations",
            get(list_active_team_invitations).post(create_active_team_invitation),
        )
        .route(
            "/team/invitations/{id}",
            delete(revoke_active_team_invitation),
        )
}
