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
    repo::TeamCreditChange,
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

fn session_hash(headers: &HeaderMap) -> Result<String, AppError> {
    let invalid = || AppError::unauthorized("请提供有效的登录会话");
    let token = super::extract_session_token(headers).ok_or_else(invalid)?;
    if headers.get_all("authorization").iter().count() > 1
        || headers
            .get_all(crate::security::SESSION_HEADER_NAME)
            .iter()
            .count()
            > 1
        || headers
            .get(crate::security::SESSION_HEADER_NAME)
            .is_some_and(|value| value.to_str().ok().map(str::trim) != Some(token.as_str()))
        || headers.get("authorization").is_some_and(|value| {
            value
                .to_str()
                .ok()
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim)
                != Some(token.as_str())
        })
    {
        return Err(invalid());
    }
    Ok(beeftv_core::password::sha256_hex(&token))
}

async fn member_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(String, ledger::Principal), AppError> {
    let hash = session_hash(headers)?;
    let (team, member) = resolve_active_team_and_member(state, headers).await?;
    Ok((
        team.id,
        ledger::Principal::member(&state.workspace_id, &member.id, &hash),
    ))
}

pub(super) enum PointAccess {
    AccountRead,
    AccountWrite,
    WorkspaceRead,
    WorkspaceWrite,
}
use PointAccess::{AccountRead, AccountWrite, WorkspaceRead, WorkspaceWrite};

fn write_access(uri: &axum::http::Uri) -> PointAccess {
    if uri
        .path()
        .strip_prefix("/api")
        .unwrap_or(uri.path())
        .starts_with("/teams/")
    {
        WorkspaceWrite
    } else {
        AccountWrite
    }
}

pub(super) async fn point_actor(
    state: &AppState,
    headers: &HeaderMap,
    access: PointAccess,
) -> Result<ledger::Principal, AppError> {
    if matches!(access, WorkspaceRead | WorkspaceWrite)
        && !state.security.require_auth
        && !crate::access::claims_account(headers)
    {
        return Ok(ledger::Principal::local(&state.workspace_id));
    }
    let hash = session_hash(headers)?;
    let account = Account::from_headers(&state.db, headers, true).await?;
    account.require_team_management()?;
    let bound = account.bound_account(headers)?;
    if matches!(access, AccountWrite | WorkspaceWrite)
        && !bound
        && crate::security::explicit_session(headers, true).is_none()
    {
        return Err(AppError::conflict("当前页面未绑定账号，请刷新后重试"));
    }
    Ok(ledger::Principal::account(
        &state.workspace_id,
        &account.id,
        &hash,
    ))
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
    fn change<'a>(&'a self, actor: &'a ledger::Principal) -> TeamCreditChange<'a> {
        TeamCreditChange {
            actor,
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
    let actor = point_actor(&state, &headers, write_access(&uri)).await?;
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
    let access = if member_path {
        AccountWrite
    } else {
        WorkspaceWrite
    };
    let actor = point_actor(&state, &headers, access).await?;
    let actor = if member_path {
        actor.require_team_admin()?
    } else {
        actor
    };
    let change = TeamCreditChange {
        actor: &actor,
        operation_id: req.operation_id.trim(),
        delta: req.delta,
        note: req.reason.trim(),
        expected_balance: req.expected_balance,
    };
    let (team, event) =
        TeamService::adjust_credits(&state.db, &state.workspace_id, &team_id, change).await?;
    if member_path {
        let view = super::team_detail_view(&state, &team, actor.id()).await?;
        Ok(ok(
            json!({"team":view,"delta":event.amount,"reason":event.note,
            "balanceAfter":team.credit_balance,"eventId":event.id}),
        ))
    } else {
        Ok(ok(json!({"team":team,"ledger":event})))
    }
}

async fn list_teams(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, AccountRead).await?;
    let teams = ledger::teams(state.db.pool(), &actor).await?;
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
    let actor = point_actor(&state, &headers, AccountRead).await?;
    let (points, usage, members) = ledger::administration(state.db.pool(), &id, &actor).await?;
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
    let actor = point_actor(&state, &headers, AccountRead).await?;
    let Query(filter) = query.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(json!(
        ledger::ledger(state.db.pool(), &actor, &team, filter).await?
    )))
}

async fn correct_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team, event)): Path<(String, String)>,
    body: Result<Json<ledger::Correction>, JsonRejection>,
) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, AccountWrite).await?;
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
    let actor = point_actor(&state, &headers, write_access(&uri)).await?;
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
    let (team, actor) = member_actor(&state, &headers).await?;
    Ok(ok(ledger::account(state.db.pool(), &team, &actor).await?))
}

async fn admin_points(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team): Path<String>,
) -> ApiResult<ledger::PointView> {
    let actor = point_actor(&state, &headers, WorkspaceRead).await?;
    Ok(ok(ledger::account(state.db.pool(), &team, &actor).await?))
}

async fn team_usage(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let (team, actor) = member_actor(&state, &headers).await?;
    Ok(ok(json!(
        ledger::member_usage(state.db.pool(), &team, &actor).await?
    )))
}

async fn admin_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team): Path<String>,
) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, WorkspaceRead).await?;
    Ok(ok(json!(
        ledger::member_usage(state.db.pool(), &team, &actor).await?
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
    let (team, actor) = member_actor(&state, &headers).await?;
    let Query(q) = query.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(ledger::available(
        state.db.pool(),
        &team,
        &actor,
        actor.id(),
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
    let actor = point_actor(&state, &headers, WorkspaceRead).await?;
    let Query(q) = query.map_err(|_| LedgerError::Invalid)?;
    Ok(ok(json!(
        ledger::generation_costs(state.db.pool(), &team, &actor, q).await?
    )))
}

async fn resolve_cost(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team, charge)): Path<(String, String)>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let actor = point_actor(&state, &headers, WorkspaceWrite).await?;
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
