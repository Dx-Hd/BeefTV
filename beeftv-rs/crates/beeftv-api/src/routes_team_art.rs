//! Team art review is a sequence of individually confirmed calls. Never enqueue
//! these stages in the generic task runner or accept a client-supplied upstream.
mod models;
mod wire;

use crate::{ApiError, ApiResult, AppState, ok, routes_team_workspace::resolve_active_team_and_member};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State, rejection::QueryRejection},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::{AppError, ErrorReason, password::sha256_hex};
use beeftv_db::repo_team_art::{self as art, Actor, Quote, Request};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

impl From<art::Error> for ApiError {
    fn from(e: art::Error) -> Self {
        use art::Error;
        let msg = e.to_string();
        Self(match e {
            Error::Invalid => AppError::bad_request(msg),
            Error::Mode => AppError::new(422, msg),
            Error::Forbidden => AppError::forbidden(msg),
            Error::Missing => AppError::not_found(msg),
            Error::Changed => AppError::conflict(msg)
                .with_reason(ErrorReason::Custom("team_generation_changed".into())),
            Error::Collision | Error::Review => AppError::conflict(msg),
            Error::Db(e) => return e.into(),
            Error::Ledger(e) => return e.into(),
            Error::Sql(e) => AppError::internal(e),
        })
    }
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/team/art-critique/models", get(list))
        .route("/team/art-critique/active", get(active))
        .route("/team/art-critique/report", get(report))
        .route("/team/art-critique/quote", post(quote))
        .route("/team/art-critique/submit", post(submit))
        .route("/team/art-critique/lookup", post(lookup))
        .route("/team/art-critique/resume", post(resume))
        .route("/team/art-critique/cancel", post(cancel))
        .route("/team/art-critique/apply", post(apply))
        .layer(DefaultBodyLimit::max(1100 * 1024))
}

async fn actor(s: &AppState, h: &HeaderMap, write: bool) -> Result<Actor, ApiError> {
    let token = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|v| !v.is_empty() && h.get_all("authorization").iter().count() == 1)
        .ok_or_else(|| AppError::unauthorized("需要团队成员会话"))?;
    let (team, m) = resolve_active_team_and_member(s, h).await?;
    if !(matches!(m.role.as_str(), "owner" | "admin" | "editor" | "member")
        || (!write && m.role == "viewer"))
    {
        return Err(art::Error::Forbidden.into());
    }
    Ok(Actor {
        workspace: s.workspace_id.clone(),
        team: team.id,
        member: m.id,
        session_hash: sha256_hex(token),
    })
}

fn read<T: DeserializeOwned>(raw: &Bytes) -> Result<T, ApiError> {
    if !beeftv_providers::client::validate_json_keys(raw) {
        return Err(art::Error::Invalid.into());
    }
    serde_json::from_slice(raw).map_err(|_| art::Error::Invalid.into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    request: Request,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    request: Request,
    quote: Quote,
    confirmed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Node {
    canvas_id: String,
    node_id: String,
}
impl Node {
    fn parse(input: Result<Query<Self>, QueryRejection>) -> Result<Self, ApiError> {
        let Query(node) = input.map_err(|_| art::Error::Invalid)?;
        if [&node.canvas_id, &node.node_id]
            .iter()
            .any(|s| s.is_empty() || s.len() > 80 || s.trim() != *s || s.chars().any(char::is_control))
        {
            return Err(art::Error::Invalid.into());
        }
        Ok(node)
    }
}

async fn list(State(s): State<AppState>, h: HeaderMap) -> ApiResult<Value> {
    actor(&s, &h, false).await?;
    let rows: Vec<_> = models::catalog(&s)
        .await?
        .iter()
        .map(|(key, model)| model.view(key))
        .collect();
    Ok(ok(json!({"models":rows})))
}

async fn active(
    State(s): State<AppState>,
    h: HeaderMap,
    query: Result<Query<Node>, QueryRejection>,
) -> ApiResult<Value> {
    let a = actor(&s, &h, false).await?;
    let q = Node::parse(query)?;
    Ok(ok(art::active(s.db.pool(), &a, &q.canvas_id, &q.node_id).await?))
}

async fn report(
    State(s): State<AppState>,
    h: HeaderMap,
    query: Result<Query<Node>, QueryRejection>,
) -> ApiResult<Value> {
    let a = actor(&s, &h, false).await?;
    let q = Node::parse(query)?;
    let (mut report, current) = art::verification(s.db.pool(), &a, &q.canvas_id, &q.node_id).await?;
    if let Some((id, sha)) = current {
        match wire::source(&s, &a, &id).await {
            Ok(image) if image.sha == sha => (),
            Err(e) if e.0.status >= 500 => return Err(e),
            _ => report["status"] = json!("stale"),
        }
    }
    Ok(ok(report))
}

async fn quote(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> ApiResult<Value> {
    let a = actor(&s, &h, true).await?;
    let r = read(&body)?;
    let wire = wire::prepare(&s, &a, &r).await?;
    art::validate_quote(s.db.pool(), &a, &r, &wire.frozen).await?;
    Ok(ok(json!(wire.frozen.quote)))
}

async fn submit(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> ApiResult<Value> {
    let a = actor(&s, &h, true).await?;
    let Submission {
        request: r,
        quote,
        confirmed,
    } = read(&body)?;
    if !confirmed || quote.confirmation.len() != 64 {
        return Err(art::Error::Invalid.into());
    }
    if let Some(receipt) = art::lookup(s.db.pool(), &a, &r, Some(&quote)).await? {
        return Ok(ok(json!({"receipt":receipt,"replayed":true})));
    }
    let preparation = wire::prepare(&s, &a, &r).await?.frozen;
    let (mut receipt, replayed) = art::reserve(s.db.pool(), &a, &r, &preparation, &quote).await?;
    if !replayed {
        // Re-open the source and model credentials after committing the reservation.
        // A mismatch leaves a resumable or refundable, known-unsent receipt.
        receipt = wire::prepare(&s, &a, &r).await?.dispatch(&s, &a, &r).await?;
    }
    Ok(ok(json!({"receipt":receipt,"replayed":replayed})))
}

async fn lookup(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> ApiResult<Value> {
    let a = actor(&s, &h, false).await?;
    let Stage { request: r } = read(&body)?;
    let view = art::lookup(s.db.pool(), &a, &r, None)
        .await?
        .unwrap_or_else(|| json!({"state":"missing"}));
    Ok(ok(view))
}

async fn resume(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> ApiResult<Value> {
    let a = actor(&s, &h, true).await?;
    let Stage { request: r } = read(&body)?;
    let view = art::lookup(s.db.pool(), &a, &r, None)
        .await?
        .ok_or(art::Error::Missing)?;
    if view["state"] != "ready" {
        return Ok(ok(view));
    }
    Ok(ok(wire::prepare(&s, &a, &r).await?.dispatch(&s, &a, &r).await?))
}

async fn cancel(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> ApiResult<Value> {
    let a = actor(&s, &h, true).await?;
    let Stage { request: r } = read(&body)?;
    Ok(ok(art::cancel(s.db.pool(), &a, &r).await?))
}

async fn apply(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> ApiResult<Value> {
    let a = actor(&s, &h, true).await?;
    let delivery: art::Delivery = read(&body)?;
    if let Some(receipt) = art::delivered(s.db.pool(), &a, &delivery).await? {
        return Ok(ok(receipt));
    }
    let image = wire::source(&s, &a, &delivery.resource_id).await?;
    let (receipt, updated) = art::apply(s.db.pool(), &a, &delivery, &image.resource, &image.sha).await?;
    if let Some(row) = updated {
        crate::routes_canvas_compat::notify_canvas_updated(&row)
    }
    Ok(ok(receipt))
}
