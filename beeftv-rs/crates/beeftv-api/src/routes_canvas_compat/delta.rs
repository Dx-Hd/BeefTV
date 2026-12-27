use super::{canvas_write_error, notify_canvas_updated};
use crate::{
    ApiResult, AppState, ok, routes_team_collab::extract_session_token,
    routes_team_workspace::resolve_active_team_and_member,
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::repo_operations::{self, CanvasMember, Operation};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    op_id: String,
    expected_revision: i64,
    delta: Value,
}

pub(crate) async fn personal(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Request>,
) -> ApiResult<Value> {
    submit(&state, &id, &state.workspace_id, None, body).await
}

pub(crate) async fn team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Request>,
) -> ApiResult<Value> {
    let (team, member) = resolve_active_team_and_member(&state, &headers).await?;
    let token =
        extract_session_token(&headers).ok_or_else(|| AppError::unauthorized("请先进入团队"))?;
    let proof = CanvasMember {
        workspace: state.workspace_id.clone(),
        secret_hash: sha256_hex(&token),
    };
    submit(&state, &id, &team.id, Some((member.id, proof)), body).await
}

async fn submit(
    state: &AppState,
    id: &str,
    owner: &str,
    member: Option<(String, CanvasMember)>,
    mut req: Request,
) -> ApiResult<Value> {
    if id.is_empty()
        || id.len() > 200
        || id.chars().any(char::is_control)
        || req.op_id.trim().is_empty()
        || req.op_id.len() > 512
        || req.op_id.chars().any(char::is_control)
        || !req.delta.is_object()
        || !(1..9_007_199_254_740_991).contains(&req.expected_revision)
    {
        return Err(AppError::bad_request("请提供有效画布、版本和操作号").into());
    }
    req.delta.sort_all_objects();
    let op = Operation {
        user: owner.to_owned(),
        op: "canvas.document.patch".to_owned(),
        id: req.op_id,
        actor: "manual".to_owned(),
        client: member.as_ref().map(|m| m.0.clone()).unwrap_or_default(),
        label: String::new(),
        turn: String::new(),
        hash: sha256_hex(&json!([id, req.expected_revision, req.delta]).to_string()),
    };
    let (receipt, saved) = repo_operations::patch_canvas(
        state.db.pool(),
        &op,
        id,
        req.expected_revision,
        req.delta,
        member.as_ref().map(|m| &m.1),
    )
    .await
    .map_err(canvas_write_error)?;
    if let Some(row) = saved {
        notify_canvas_updated(&row)
    }
    Ok(ok(receipt))
}
