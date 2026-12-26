//! 发放、兼容调整与重试共用一条记账路径，团队角色不授予系统积分权限。

use crate::{ApiResult, AppState, access::Account, ok, routes_team_workspace::member_view};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::repo::{self, TeamCreditChange};
use beeftv_domain::TeamService;
use serde::Deserialize;
use serde_json::{Value, json};

async fn point_actor(
    state: &AppState,
    headers: &HeaderMap,
    local: bool,
) -> Result<String, AppError> {
    if local && !state.security.require_auth && super::extract_session_token(headers).is_none() {
        return Ok(state.workspace_id.clone());
    }
    let account = Account::from_headers(&state.db, headers, true).await?;
    if !account.permits("points") {
        return Err(AppError::forbidden("当前账号没有系统积分管理权限"));
    }
    Ok(account.id)
}

pub(super) async fn require_initial_credits(
    state: &AppState,
    headers: &HeaderMap,
    amount: i64,
) -> Result<(), AppError> {
    point_actor(state, headers, true).await?;
    if !(1..=repo::MAX_POINTS).contains(&amount) {
        return Err(AppError::bad_request("初始积分超出允许范围"));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    #[serde(default)]
    operation_id: String,
    amount: i64,
    #[serde(default)]
    note: String,
    expected_balance: Option<i64>,
}

impl Grant {
    fn change<'a>(&'a self, actor: &'a str) -> TeamCreditChange<'a> {
        TeamCreditChange {
            actor_id: actor,
            operation_id: self.operation_id.trim(),
            delta: self.amount,
            note: self.note.trim(),
            expected_balance: self.expected_balance,
        }
    }
}

async fn grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<String>,
    Json(grant): Json<Grant>,
) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, true).await?;
    if grant.amount <= 0 {
        return Err(AppError::bad_request("发放数量必须大于零").into());
    }
    let (team, event) = TeamService::adjust_credits(
        &state.db,
        &state.workspace_id,
        &team_id,
        grant.change(&actor),
    )
    .await?;
    Ok(ok(
        json!({"account":{"teamId":team.id,"balance":team.credit_balance}, "event":event}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Adjustment {
    #[serde(default)]
    operation_id: String,
    delta: i64,
    #[serde(default)]
    reason: String,
    expected_balance: Option<i64>,
}

async fn adjust(
    state: AppState,
    headers: HeaderMap,
    team_id: String,
    req: Adjustment,
    member_path: bool,
) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, !member_path).await?;
    if member_path {
        let (_, role) = super::require_team_member(&state, &team_id, &actor).await?;
        if !matches!(role.as_str(), "owner" | "admin") {
            return Err(AppError::forbidden("仅团队所有者或管理员可调整积分").into());
        }
    }
    let change = TeamCreditChange {
        actor_id: &actor,
        operation_id: req.operation_id.trim(),
        delta: req.delta,
        note: req.reason.trim(),
        expected_balance: req.expected_balance,
    };
    let (team, event) =
        TeamService::adjust_credits(&state.db, &state.workspace_id, &team_id, change).await?;
    if member_path {
        let view = super::team_detail_view(&state, &team, &actor).await?;
        Ok(ok(
            json!({"team":view,"delta":event.amount,"reason":event.note,
            "balanceAfter":team.credit_balance,"eventId":event.id}),
        ))
    } else {
        Ok(ok(json!({"team":team,"ledger":event})))
    }
}

async fn list_teams(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    point_actor(&state, &headers, false).await?;
    Ok(ok(json!(
        repo::list_teams(state.db.pool(), &state.workspace_id).await?
    )))
}

async fn team_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    point_actor(&state, &headers, false).await?;
    let team = repo::get_team(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("团队不存在"))?;
    let members = repo::list_team_members(state.db.pool(), &id).await?;
    let events = repo::list_team_point_events(state.db.pool(), &id).await?;
    Ok(ok(json!({
        "account":{"teamId":team.id, "balance":team.credit_balance},
        "members":members.iter().map(member_view).collect::<Vec<_>>(),
        "events":events,
        "usage":[]
    })))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/team/account/point-admin/teams", get(list_teams))
        .route("/team/account/point-admin/teams/{id}", get(team_detail))
        .route(
            "/team/account/point-admin/teams/{id}/points/grants",
            post(grant),
        )
        .route("/teams/{id}/points/grants", post(grant))
        .route(
            "/teams/{id}/credits",
            post(|State(s), h, Path(id), Json(req)| adjust(s, h, id, req, false)),
        )
        .route(
            "/team/teams/{id}/credits",
            post(|State(s), h, Path(id), Json(req)| adjust(s, h, id, req, true)),
        )
}
