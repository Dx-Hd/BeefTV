//! 发放、兼容调整与重试共用一条记账路径，团队角色不授予系统积分权限。

use crate::{
    ApiError, ApiResult, AppState,
    access::Account,
    ok,
    routes_team_workspace::{member_view, resolve_active_team_and_member},
};
use axum::{
    Json,
    extract::{
        OriginalUri, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::HeaderMap,
    routing::{get, post, put},
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{
    repo::{self, TeamCreditChange},
    repo_team_ledger::{self as ledger, LedgerError},
};
use beeftv_domain::TeamService;
use serde::Deserialize;
use serde_json::{Value, json};

impl From<LedgerError> for ApiError {
    fn from(error: LedgerError) -> Self {
        let message = error.to_string();
        let reason = |key: &str| ErrorReason::Custom(key.into());
        Self(match error {
            LedgerError::Invalid => AppError::bad_request(message),
            LedgerError::NotFound => AppError::not_found(message),
            LedgerError::Forbidden => AppError::forbidden(message),
            LedgerError::GrantChanged => {
                AppError::conflict(message).with_reason(reason("team_point_grant_changed"))
            }
            LedgerError::CorrectionFunds => {
                AppError::conflict(message).with_reason(reason("team_point_correction_funds"))
            }
            LedgerError::Review => {
                AppError::conflict(message).with_reason(reason("team_generation_changed"))
            }
            LedgerError::OperationConflict | LedgerError::LimitChanged => {
                AppError::conflict(message)
            }
            LedgerError::Funds | LedgerError::Quota | LedgerError::Overflow => {
                AppError::new(422, message)
            }
            LedgerError::Sql(err) => AppError::internal(err),
        })
    }
}

async fn admin_team(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    local: bool,
) -> Result<String, ApiError> {
    let actor = point_actor(state, headers, local).await?;
    repo::get_team(state.db.pool(), &state.workspace_id, id)
        .await?
        .ok_or(LedgerError::NotFound)?;
    Ok(actor)
}

fn management_path(uri: &axum::http::Uri) -> bool {
    uri.path()
        .strip_prefix("/api")
        .unwrap_or(uri.path())
        .starts_with("/teams/")
}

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
    OriginalUri(uri): OriginalUri,
    Path(team_id): Path<String>,
    Json(grant): Json<Grant>,
) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, management_path(&uri)).await?;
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
    let teams = repo::list_teams(state.db.pool(), &state.workspace_id).await?;
    Ok(ok(Value::Array(
        teams
            .iter()
            .map(|team| {
                json!({
                    "id":team.id,"name":team.name,"createdAt":team.created_at
                })
            })
            .collect(),
    )))
}

async fn team_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    admin_team(&state, &headers, &id, false).await?;
    let members = repo::list_team_members(state.db.pool(), &id).await?;
    let (points, usage) = ledger::administration(state.db.pool(), &id).await?;
    Ok(ok(json!({
        "account":points.account,
        "members":members.iter().map(member_view).collect::<Vec<_>>(),
        "events":points.events,
        "usage":usage
    })))
}

async fn ledger_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team): Path<String>,
    query: Result<Query<ledger::LedgerFilter>, QueryRejection>,
) -> ApiResult<Value> {
    admin_team(&state, &headers, &team, false).await?;
    let Query(filter) = query.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(json!(
        ledger::ledger(state.db.pool(), &state.workspace_id, &team, filter).await?
    )))
}

async fn correct_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team, event)): Path<(String, String)>,
    body: Result<Json<ledger::Correction>, JsonRejection>,
) -> ApiResult<Value> {
    let actor = admin_team(&state, &headers, &team, false).await?;
    let Json(req) = body.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(json!(
        ledger::correct_grant(state.db.pool(), &team, &actor, &event, req).await?
    )))
}

async fn set_limit(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path((team, member)): Path<(String, String)>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let actor = admin_team(&state, &headers, &team, management_path(&uri)).await?;
    let revision = req["revision"].as_i64().ok_or(LedgerError::Invalid)?;
    let limit = match req.get("limit") {
        Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or(LedgerError::Invalid)?),
        None => return Err(LedgerError::Invalid.into()),
    };
    ledger::set_limit(state.db.pool(), &team, &actor, &member, limit, revision).await?;
    Ok(ok(json!({"updated":true})))
}

async fn team_points(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<ledger::PointView> {
    let (team, _) = resolve_active_team_and_member(&state, &headers).await?;
    Ok(ok(ledger::account(state.db.pool(), &team.id, true).await?))
}

async fn admin_points(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team): Path<String>,
) -> ApiResult<ledger::PointView> {
    admin_team(&state, &headers, &team, true).await?;
    Ok(ok(ledger::account(state.db.pool(), &team, false).await?))
}

async fn team_usage(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let (team, member) = resolve_active_team_and_member(&state, &headers).await?;
    let only_self =
        (!matches!(member.role.as_str(), "admin" | "owner")).then_some(member.id.as_str());
    Ok(ok(json!(
        ledger::member_usage(state.db.pool(), &team.id, only_self).await?
    )))
}

async fn admin_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team): Path<String>,
) -> ApiResult<Value> {
    admin_team(&state, &headers, &team, true).await?;
    Ok(ok(json!(
        ledger::member_usage(state.db.pool(), &team, None).await?
    )))
}

#[derive(Deserialize)]
struct AvailabilityRequest {
    #[serde(default)]
    required: i64,
}

async fn availability(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<AvailabilityRequest>, QueryRejection>,
) -> ApiResult<ledger::Availability> {
    let (team, member) = resolve_active_team_and_member(&state, &headers).await?;
    let Query(q) = query.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(ledger::available(
        state.db.pool(),
        &team.id,
        &member.id,
        q.required,
    )
    .await?))
}

async fn generation_costs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team): Path<String>,
    query: Result<Query<ledger::CostFilter>, QueryRejection>,
) -> ApiResult<Value> {
    admin_team(&state, &headers, &team, true).await?;
    let Query(q) = query.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(json!(
        ledger::generation_costs(state.db.pool(), &team, q).await?
    )))
}

async fn resolve_cost(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team, charge)): Path<(String, String)>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let actor = admin_team(&state, &headers, &team, true).await?;
    let status = req["status"].as_str().ok_or(LedgerError::Invalid)?;
    let note = req["note"].as_str().ok_or(LedgerError::Invalid)?;
    Ok(ok(json!(
        ledger::resolve_generation(state.db.pool(), &team, &charge, &actor, status, note).await?
    )))
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/team/account/point-admin/teams", get(list_teams))
        .route("/team/account/point-admin/teams/{id}", get(team_detail))
        .route(
            "/team/account/point-admin/teams/{id}/ledger",
            get(ledger_page),
        )
        .route(
            "/team/account/point-admin/teams/{id}/ledger/{event}/corrections",
            post(correct_grant),
        )
        .route(
            "/team/account/point-admin/teams/{id}/members/{member}/point-limit",
            put(set_limit),
        )
        .route("/teams/{id}/members/{member}/point-limit", put(set_limit))
        .route("/team/points", get(team_points))
        .route("/team/points/usage", get(team_usage))
        .route("/team/points/availability", get(availability))
        .route("/teams/{id}/points", get(admin_points))
        .route("/teams/{id}/points/usage", get(admin_usage))
        .route("/teams/{id}/generation-costs", get(generation_costs))
        .route(
            "/teams/{id}/generation-costs/{charge}/resolution",
            post(resolve_cost),
        )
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
