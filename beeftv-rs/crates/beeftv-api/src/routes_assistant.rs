//! The personal UI and background continuations share one Durable runtime and operation registry.
mod chat;
mod host;
mod production;
mod runtime;

use crate::{ApiError, ApiResult, AppState, assistant_access, ok, routes_operations};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_agent::{AssistantChatInput, AssistantHistoryView, skill_context};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{
    DbError, repo_operations,
    repo_turns::{self as turns, Turn, continuations as follow},
};
use serde_json::{Value, json};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, ApiError>;
fn invalid(msg: &str) -> ApiError {
    AppError::bad_request(msg).into()
}
fn conflict(reason: &str, msg: &str) -> ApiError {
    AppError::conflict(msg)
        .with_reason(ErrorReason::Custom(reason.into()))
        .into()
}
fn text<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj[key].as_str().unwrap_or_default().trim()
}
fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn id<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    let id = text(object, key);
    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(invalid(&format!("缺少有效的 {key}")));
    }
    Ok(id)
}
async fn session(s: &AppState, canvas: &str, session: &str) -> Result<()> {
    if canvas.is_empty() || session.is_empty() {
        return Err(invalid("画布和会话必填"));
    }
    if s.agent.get_session(session).await?.canvas_project_id != canvas {
        return Err(AppError::not_found("该会话不属于此画布").into());
    }
    s.agent.workspace_ops().get_canvas_raw_json(canvas).await?;
    Ok(())
}
async fn source(s: &AppState, turn: &str, canvas: &str) -> Result<Turn> {
    let t = turns::get(s.db.pool(), &s.workspace_id, turn).await?;
    if t.canvas_id != canvas {
        return Err(AppError::not_found("当前画布没有这轮对话").into());
    }
    session(s, canvas, &t.session_id).await?;
    if t.status != "completed"
        || t.permission_mode == "read-only"
        || t.seq
            <= turns::context(s.db.pool(), &s.workspace_id, &t.session_id)
                .await?
                .0
    {
        return Err(conflict(
            "continuation_intent_changed",
            "此轮操作权限已失效，请刷新并重新确认",
        ));
    }
    Ok(t)
}
fn proposal(order: &Value) -> Value {
    let mut p = json!({"proposalId":order["proposalId"],"orderId":order["orderId"],"kind":order["kind"],
        "nodeIds":order["nodeIds"],"model":order["model"],"modelKey":order["modelKey"],"pricing":order["pricing"],
        "status":order["status"],"approvalMode":order["approvalMode"],"estimate":order["estimate"],"note":order["note"],
        "targets":order["targetViews"],"order":order,"source":{"canvasId":order["canvasId"],"canvasRevision":order["canvasRevision"],
        "modelConfigRevision":order["modelConfigRevision"]}});
    if !array(&order["productionNodeIds"]).is_empty() {
        p["production"] = order["production"].clone();
    }
    p
}
async fn view(s: &AppState, t: &Turn) -> Result<Value> {
    let i = t.input()?;
    let output = t.output()?;
    let supplements = array(&i["supplementInputs"]);
    let mut row = json!({"turnId":t.id,"sessionId":t.session_id,"requestId":t.request_id,
        "createdAt":t.created_at,"updatedAt":t.updated_at,"status":t.status,"proposalsInvalidated":t.intent_revoked,
        "userText":i["message"],"selectedNodeIds":i["selectedNodeIds"],"permissionMode":t.permission_mode,
        "attachments":i["attachments"],"references":i["references"],"skills":i["skills"],
        "supplementInputs":supplements,"supplements":supplements.iter().map(|v|text(v,"message")).collect::<Vec<_>>(),
        "reply":"","toolCalls":[],"reasoning":[],"change":null,"error":null,"cancelled":t.status=="cancelled"});
    if !t.continuation_id.is_empty() {
        row["continuationId"] = json!(t.continuation_id)
    }
    if let Some(map) = output.as_object() {
        row.as_object_mut().unwrap().extend(map.clone());
    }
    row["outputs"] = json!(
        repo_operations::turn_outputs(s.db.pool(), &s.workspace_id, &t.session_id, &t.id, false)
            .await?
    );
    let data = skill_context::turn_data(&s.db, &s.workspace_id, &t.id).await?;
    if data["skills"].is_array() {
        row["skills"] = data["skills"].clone()
    }
    row["scriptProposals"] = data["scriptProposals"].clone();
    if let Some(items) = row["scriptProposals"].as_array_mut() {
        for item in items.iter_mut().filter(|v| v.is_object()) {
            item["canReject"] = json!(true)
        }
    }
    let orders = turns::orders::turn_orders(s.db.pool(), &s.workspace_id, &t.id).await?;
    row["proposals"] = json!(orders.iter().map(proposal).collect::<Vec<_>>());
    Ok(row)
}

pub(crate) async fn history(s: &AppState, base: AssistantHistoryView) -> Result<Value> {
    let sid = &base.session_id;
    if sid.is_empty() {
        return Ok(json!(base));
    }
    let (after, plan) = turns::context(s.db.pool(), &s.workspace_id, sid).await?;
    let rows = turns::list(s.db.pool(), &s.workspace_id, sid).await?;
    let mut by_id = rows
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect::<HashMap<_, _>>();
    let mut turns = vec![];
    let mut active = Value::Null;
    for legacy in base.turns {
        if let Some(t) = by_id.remove(&legacy.turn_id) {
            let mut row = view(s, &t).await?;
            if t.active() {
                row["status"] = json!("running");
                active = row
            } else {
                row["previousScope"] = json!(t.seq <= after);
                turns.push(row)
            }
        } else {
            let outputs = repo_operations::turn_outputs(
                s.db.pool(),
                &s.workspace_id,
                sid,
                &legacy.turn_id,
                true,
            )
            .await?;
            let mut row = json!(legacy);
            row["outputs"] = json!(outputs);
            turns.push(row)
        }
    }
    Ok(json!({"sessionId":sid,"plan":plan,"active":active,"turns":turns}))
}

async fn undo(
    State(s): State<AppState>,
    Path(turn): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let canvas = id(&body, "canvasId")?;
    let t = turns::get(s.db.pool(), &s.workspace_id, &turn).await?;
    if t.canvas_id != canvas || t.permission_mode == "read-only" || t.active() {
        return Err(conflict("turn_has_no_change", "此轮没有可撤销的改动"));
    }
    let receipt = routes_operations::undo_turn(&s, &turn, canvas)
        .await
        .map_err(|e| match e.0.status {
            404 => conflict("turn_has_no_change", "此轮没有可撤销的改动"),
            409 => conflict("canvas_changed_since_turn", "画布后续已有改动，请先核对"),
            _ => e,
        })?;
    Ok(ok(receipt))
}

pub(crate) async fn wake_script(
    s: &AppState,
    turn: &str,
    proposal: &str,
    message: &str,
) -> Result<Value> {
    let t = turns::get(s.db.pool(), &s.workspace_id, turn).await?;
    let t = source(s, turn, &t.canvas_id).await?;
    if t.output()?["undone"] == true {
        return Err(conflict("turn_undone", "该轮已经撤销"));
    }
    let input = AssistantChatInput {
        canvas_id: t.canvas_id,
        session_id: Some(t.session_id),
        permission_mode: Some(t.permission_mode),
        request_id: Some(format!("script-run-{proposal}")),
        message: message.to_owned(),
        ..Default::default()
    };
    if t.intent_revoked {
        return Err(conflict("continuation_intent_changed", "此操作已失效"));
    }
    let opened = chat::start(s, input, None, false).await?;
    Ok(
        json!({"turnId":opened.turn.id,"sessionId":opened.turn.session_id,"requestId":opened.turn.request_id}),
    )
}

pub(crate) fn resume(s: AppState) {
    tokio::spawn(async move {
        if runtime::restore(&s).await.is_err() {
            tracing::error!("助手任务恢复初始化失败")
        }
    });
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/assistant/chat", post(chat::chat))
        .route("/assistant/steer", post(chat::steer))
        .route("/assistant/turns/{turn}/undo", post(undo))
        .route(
            "/assistant/turns/{turn}/proposals/{proposal}/run",
            post(production::check),
        )
        .route(
            "/assistant/turns/{turn}/proposals/{proposal}/production",
            post(production::confirm),
        )
        .route("/assistant/generation-orders", get(production::orders))
        .route(
            "/assistant/generation-orders/{proposal}/approve",
            post(production::approve),
        )
        .route(
            "/assistant/continuations",
            get(production::list).post(production::arm),
        )
        .route(
            "/assistant/continuations/{id}/manifest",
            post(production::manifest),
        )
        .route("/assistant/continuations/cancel", post(production::cancel))
        .route(
            "/assistant/runtime/continuations/{id}/verify",
            post(runtime::verify),
        )
        .route("/assistant/runtime/turns/{id}", get(runtime::read))
        .route(
            "/assistant/runtime/turns/{id}/complete",
            post(runtime::complete),
        )
        .route(
            "/assistant/runtime/turns/{id}/bind-session",
            post(runtime::bind_session),
        )
        .route(
            "/assistant/runtime/turns/{id}/native-rehydrate",
            post(runtime::native_history),
        )
        .route("/assistant/runtime/turns", post(runtime::begin))
}
