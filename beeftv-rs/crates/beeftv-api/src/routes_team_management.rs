//! 团队成员页和系统管理页使用同一套团队、成员及分组约束。
use crate::{ApiResult, AppState, ok, routes_team_workspace::resolve_active_team_and_member};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
    routing::{delete, get, patch, put},
};
use beeftv_core::{AppError, password};
use beeftv_db::{repo, repo_team_admin as admin};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{require_super_admin, ui_team_role};

#[derive(Deserialize)]
struct Target {
    id: Option<String>,
    member_id: Option<String>,
    group_id: Option<String>,
    invitation_id: Option<String>,
}

pub(super) async fn check_workspace_team(state: &AppState, id: &str) -> Result<(), AppError> {
    repo::get_team(state.db.pool(), &state.workspace_id, id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("团队不存在"))?;
    Ok(())
}

impl Target {
    async fn team(
        &self,
        state: &AppState,
        headers: &HeaderMap,
        admin_only: bool,
    ) -> Result<String, AppError> {
        if let Some(id) = &self.id {
            if state.security.require_auth {
                require_super_admin(state, headers).await?;
            }
            check_workspace_team(state, id).await?;
            return Ok(id.clone());
        }
        let (team, member) = resolve_active_team_and_member(state, headers).await?;
        if admin_only && !matches!(member.role.as_str(), "owner" | "admin") {
            return Err(AppError::forbidden("仅团队管理员可以执行此操作"));
        }
        if self.member_id.as_ref() == Some(&member.id) && self.group_id.is_none() {
            return Err(AppError::forbidden("不能更改自己的团队角色或状态"));
        }
        Ok(team.id)
    }

    fn group(&self) -> Result<&str, AppError> {
        self.group_id
            .as_deref()
            .ok_or_else(|| AppError::bad_request("缺少分组编号"))
    }

    fn member(&self) -> Result<&str, AppError> {
        self.member_id
            .as_deref()
            .ok_or_else(|| AppError::bad_request("缺少成员编号"))
    }
}

pub(super) fn valid_role(role: &str) -> Result<&'static str, AppError> {
    match role {
        "admin" => Ok("admin"),
        "editor" => Ok("editor"),
        "viewer" => Ok("viewer"),
        _ => Err(AppError::bad_request("无效的团队成员角色")),
    }
}

#[derive(Deserialize)]
struct MemberChange {
    role: Option<String>,
    active: Option<bool>,
}

async fn update_member(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
    Json(req): Json<MemberChange>,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    let role = req.role.as_deref().map(valid_role).transpose()?;
    if role.is_none() && req.active.is_none() {
        return Err(AppError::bad_request("请指定成员角色或启用状态").into());
    }
    let updated =
        admin::update_member(state.db.pool(), &team, target.member()?, role, req.active).await?;
    if !updated {
        return Err(AppError::forbidden("不可更改该成员").into());
    }
    Ok(ok(json!({"updated":true})))
}

#[derive(Deserialize)]
struct GroupName {
    name: String,
}

impl GroupName {
    fn checked(&self) -> Result<&str, AppError> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(AppError::bad_request(
                "分组名称需为 1 至 80 个字符，不能包含控制字符",
            ));
        }
        Ok(name)
    }
}

async fn groups(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, false).await?;
    let (groups, members) = admin::groups(state.db.pool(), &team).await?;
    Ok(ok(json!({"groups": groups, "members":members})))
}

async fn create_group(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
    Json(req): Json<GroupName>,
) -> ApiResult<admin::Group> {
    let team = target.team(&state, &headers, true).await?;
    Ok(ok(admin::create_group(
        state.db.pool(),
        &team,
        req.checked()?,
    )
    .await?))
}

async fn rename_group(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
    Json(req): Json<GroupName>,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    admin::rename_group(state.db.pool(), &team, target.group()?, req.checked()?).await?;
    Ok(ok(json!({"updated":true})))
}

async fn delete_group(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    admin::delete_group(state.db.pool(), &team, target.group()?).await?;
    Ok(ok(json!({"deleted":true})))
}

#[derive(Deserialize)]
struct GroupMembership {
    present: bool,
}

async fn change_membership(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
    Json(req): Json<GroupMembership>,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    if !admin::set_group_member(
        state.db.pool(),
        &team,
        target.group()?,
        target.member()?,
        req.present,
    )
    .await?
    {
        return Err(AppError::forbidden("成员和分组必须属于当前团队").into());
    }
    Ok(ok(json!({"updated":true})))
}

#[derive(Deserialize)]
struct Invitation {
    role: String,
    hours: i64,
}

async fn invitations(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    let mut list = repo::list_team_invitations(state.db.pool(), &team).await?;
    for item in &mut list {
        item.role = ui_team_role(&item.role).into();
    }
    Ok(ok(json!(list)))
}

async fn invite(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
    Json(req): Json<Invitation>,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    let role = valid_role(&req.role)?;
    if !(1..=720).contains(&req.hours) {
        return Err(AppError::bad_request("邀请有效期需在 1 至 720 小时之间").into());
    }
    let code = Uuid::new_v4().simple().to_string()[..12].to_uppercase();
    let (id, expires_at) = repo::create_team_invitation(
        state.db.pool(),
        &team,
        &password::sha256_hex(&code),
        role,
        req.hours,
    )
    .await?;
    Ok(ok(json!({
        "invitation":{"id":id,"teamId":team,"role":role,"expiresAt":expires_at}, "code":code
    })))
}

async fn revoke(
    State(state): State<AppState>,
    Path(target): Path<Target>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let team = target.team(&state, &headers, true).await?;
    let invitation = target
        .invitation_id
        .as_deref()
        .ok_or_else(|| AppError::bad_request("缺少邀请编号"))?;
    admin::revoke_invitation(state.db.pool(), &team, invitation).await?;
    Ok(ok(json!({"revoked":true})))
}

pub(super) fn routes() -> crate::ApiRoutes {
    let mut routes = crate::ApiRoutes::new();
    for prefix in ["/team", "/teams/{id}"] {
        routes = routes
            .route(
                &format!("{prefix}/members/{{member_id}}"),
                patch(update_member),
            )
            .route(&format!("{prefix}/groups"), get(groups).post(create_group))
            .route(
                &format!("{prefix}/groups/{{group_id}}"),
                patch(rename_group).delete(delete_group),
            )
            .route(
                &format!("{prefix}/groups/{{group_id}}/members/{{member_id}}"),
                put(change_membership),
            )
            .route(
                &format!("{prefix}/invitations"),
                get(invitations).post(invite),
            )
            .route(
                &format!("{prefix}/invitations/{{invitation_id}}"),
                delete(revoke),
            );
    }
    routes
}
