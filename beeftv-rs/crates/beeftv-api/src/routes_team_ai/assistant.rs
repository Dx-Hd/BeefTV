//! 团队对话的订阅只读取持久状态。断开观察不等于取消，确认只对本轮报价生效。
use super::{
    ai::assistant::{self as db, Call, SessionChange},
    canvas,
    generation::{id, invalid, stale, strict, string},
    member, model, runtime, tools,
};
use crate::{ApiError, ApiResult, AppState, ok, team_generation as tasks};
use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::models::TeamMemberRow;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{convert::Infallible, time::Duration};
use tokio_stream::wrappers::ReceiverStream;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    canvas_id: String,
    session_id: Option<String>,
}
type Result<T> = std::result::Result<T, ApiError>;

async fn target(s: &AppState, h: &HeaderMap, q: &Target) -> Result<TeamMemberRow> {
    let m = member(s, h, false, false).await?;
    canvas(s, &m, &q.canvas_id).await?;
    Ok(m)
}
async fn status(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<Target>,
) -> ApiResult<Value> {
    let m = target(&s, &h, &q).await?;
    let models = tasks::text_models(&s, &h).await?;
    let enabled = models["models"].as_array().is_some_and(|a| !a.is_empty());
    Ok(ok(if m.role == "viewer" {
        json!({"available":false,"reason":"read_only"})
    } else if !enabled {
        json!({"available":false,"reason":"model_not_configured"})
    } else {
        json!({"available":true})
    }))
}
async fn sessions(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<Target>,
) -> ApiResult<Value> {
    let m = target(&s, &h, &q).await?;
    Ok(ok(db::sessions(s.db.pool(), &m, &q.canvas_id).await?))
}
async fn change(s: AppState, h: HeaderMap, q: Target, action: &str) -> ApiResult<Value> {
    let m = target(&s, &h, &q).await?;
    let op = match (action, q.session_id.as_deref()) {
        ("create", None) => SessionChange::Create,
        ("activate", Some(id)) => SessionChange::Activate(id),
        ("delete", Some(id)) => SessionChange::Delete(id),
        _ => return Err(invalid().into()),
    };
    Ok(ok(
        db::session_change(s.db.pool(), &m, &q.canvas_id, op).await?
    ))
}
async fn session(
    s: &AppState,
    m: &TeamMemberRow,
    canvas: &str,
    requested: Option<&str>,
) -> Result<String> {
    let data = db::sessions(s.db.pool(), m, canvas).await?;
    let sid = requested.unwrap_or_else(|| string(&data["currentSessionId"]));
    if requested.is_some()
        && !data["sessions"]
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v["sessionId"] == sid))
    {
        return Err(AppError::not_found("当前画布没有该对话").into());
    }
    Ok(sid.to_owned())
}
fn prompt_view(c: &Call) -> Result<Value> {
    let req = c.input()?;
    Ok(
        json!({"turnId":c.turn_id,"requestId":c.request_id,"sessionId":c.session_id,"userText":req["message"],
        "selectedNodeIds":req["selectedNodeIds"],"attachments":req["attachments"],"references":req["references"],
        "permissionMode":req["permissionMode"],"createdAt":c.created_at}),
    )
}

fn quote_view(c: &Call) -> Result<Value> {
    let mut q = c.quote()?;
    q.as_object_mut().ok_or_else(stale)?.remove("state");
    q["turnId"] = json!(c.turn_id);
    q["sessionId"] = json!(c.session_id);
    Ok(q)
}
fn completed(c: &Call) -> Result<Value> {
    let mut view = prompt_view(c)?;
    let result = c.result()?;
    let cancelled = matches!(c.state.as_str(), "cancelled" | "rejected");
    let failed = c.state == "failed";
    view["reply"] = json!(string(&result["reply"]));
    view["toolCalls"] = result
        .get("toolCalls")
        .cloned()
        .unwrap_or_else(|| json!([]));
    view["reasoning"] = json!([]);
    view["proposals"] = json!([]);
    view["change"] = result["change"].clone();
    view["error"] = if failed {
        json!("本次助手调用未完成，请核对任务与积分记录")
    } else {
        Value::Null
    };
    view["cancelled"] = json!(cancelled);
    Ok(view)
}

async fn history(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<Target>,
) -> ApiResult<Value> {
    let m = target(&s, &h, &q).await?;
    let sid = session(&s, &m, &q.canvas_id, q.session_id.as_deref()).await?;
    if db::legacy::is_legacy_session(&sid) {
        return Ok(ok(db::legacy::history(&s.db, &m, &q.canvas_id, &sid).await?));
    }
    let mut turns = vec![];
    let mut active = Value::Null;
    if !sid.is_empty() {
        let calls = db::calls(s.db.pool(), &m, &q.canvas_id, None, Some(&sid)).await?;
        for (index, c) in calls.iter().enumerate() {
            if calls
                .get(index + 1)
                .is_some_and(|next| next.turn_id == c.turn_id)
            {
                continue;
            }
            if c.terminal() {
                turns.push(completed(c)?);
            } else {
                active = prompt_view(c)?;
                active["status"] = json!("running");
                if c.state == "quoted" {
                    active["teamModelQuote"] = quote_view(c)?;
                } else if m.role != "viewer" {
                    runtime::resume(&s, &h, &c.turn_id);
                }
            }
        }
    }
    Ok(ok(json!({"turns":turns,"active":active,"sessionId":sid})))
}

async fn send(
    tx: &tokio::sync::mpsc::Sender<std::result::Result<String, Infallible>>,
    entry: Value,
) -> bool {
    tx.send(Ok(format!("{entry}\n"))).await.is_ok()
}

async fn chat(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(mut body): Json<Value>,
) -> Result<Response> {
    strict(
        &body,
        &[
            "canvasId",
            "sessionId",
            "turnId",
            "requestId",
            "message",
            "selectedNodeIds",
            "permissionMode",
            "modelKey",
            "attachments",
            "references",
        ],
    )?;
    let turn = id(&body["turnId"], 48)?.to_owned();
    let (m, mut t) = tools::scope(&s, &h, &turn, true, true).await?;
    if t.canvas_id != body["canvasId"]
        || body["permissionMode"]
            != if t.permission == "edit" {
                "canvas"
            } else {
                "read-only"
            }
    {
        return Err(AppError::forbidden("当前画布或回合权限不匹配").into());
    }
    let sid = id(&body["sessionId"], 128)?.to_owned();
    if db::legacy::is_legacy_session(&sid) {
        return Err(db::legacy::read_only().into());
    }
    let request = id(&body["requestId"], 128)?.to_owned();
    let key = id(&body["modelKey"], 320)?.to_owned();
    let msg = body["message"]
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 65536)
        .ok_or_else(invalid)?;
    if msg.contains("BEEFTV_TEAM_AUDIO_V1:") {
        return Err(invalid().into());
    }
    for field in ["selectedNodeIds", "attachments", "references"] {
        if body[field].is_null() {
            body[field] = json!([]);
        }
        if !body[field].as_array().is_some_and(|a| a.len() <= 64) {
            return Err(invalid().into());
        }
    }
    if session(&s, &m, &t.canvas_id, None).await? != sid {
        return Err(stale().into());
    }
    let (row, doc) = canvas(&s, &m, &t.canvas_id).await?;
    let (proof, _) = super::attachments::verify(&s, &m, &doc, &body).await?;
    body["inputProof"] = json!(proof);
    db::bind(s.db.pool(), &m, &t, &sid).await?;
    t.session_id = sid.clone();
    let call_id = runtime::call_id(&turn, 0);
    let existing = db::calls(s.db.pool(), &m, &t.canvas_id, Some(&turn), None).await?;
    if let Some(first) = existing.first() {
        if first.request_id != request || first.input()? != body {
            return Err(stale().into());
        }
        if existing
            .last()
            .is_some_and(|c| !c.terminal() && c.state != "quoted")
        {
            runtime::resume(&s, &h, &turn);
        }
    } else {
        let models = tasks::text_models(&s, &h).await?;
        let model = models["models"]
            .as_array()
            .and_then(|items| items.iter().find(|v| v["modelKey"] == key))
            .ok_or_else(stale)?;
        let q=model::quote(&s,&h,&m,&t,&json!({
            "callId":call_id,"modelKey":key,"canvasRevision":row.revision,"maxOutputTokens":model["maxOutputTokens"]
        })).await?;
        model::create(&s, &m, &t, body, q, &request).await?;
    }
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    beeftv_tasks::diagnostics::child(async move {
        if !send(&tx, json!({"type":"session","sessionId":sid})).await {
            return;
        }
        let mut quote = Value::Null;
        let mut ticks = 0u32;
        loop {
            if tx.is_closed() {
                break;
            }
            let result: Result<Call> = async {
                let (member, turn) = tools::scope(&s, &h, &turn, false, false).await?;
                let c = db::calls(
                    s.db.pool(),
                    &member,
                    &turn.canvas_id,
                    Some(&turn.turn_id),
                    None,
                )
                .await?
                .pop()
                .ok_or_else(stale)?;
                if c.request_id != request {
                    return Err(stale().into());
                }
                Ok(c)
            }
            .await;
            let Ok(c) = result else {
                send(
                    &tx,
                    json!({"type":"observer_error","reason":"team_scope_invalid"}),
                )
                .await;
                break;
            };
            if c.terminal() {
                if !quote.is_null() {
                    send(&tx, json!({"type":"team_model_quote","quote":null})).await;
                }
                if let Ok(mut event) = completed(&c) {
                    event["type"] = json!("turn_end");
                    send(&tx, event).await;
                }
                break;
            }
            let next = if c.state == "quoted" {
                match quote_view(&c) {
                    Ok(q) => q,
                    Err(_) => break,
                }
            } else {
                Value::Null
            };
            if next != quote {
                quote = next;
                if !send(&tx, json!({"type":"team_model_quote","quote":quote})).await {
                    break;
                }
            } else if ticks > 0
                && ticks.is_multiple_of(40)
                && !send(&tx, json!({"type":"lifecycle","state":"running"})).await
            {
                break;
            }
            ticks += 1;
            if ticks > 4800 {
                send(&tx, json!({"type":"observer_error","reason":"interrupted"})).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    Ok((
        [
            ("content-type", "application/x-ndjson"),
            ("cache-control", "no-store"),
            ("x-accel-buffering", "no"),
        ],
        Body::from_stream(ReceiverStream::new(rx)),
    )
        .into_response())
}

async fn confirm(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let mut keys = model::FIELDS.to_vec();
    keys.extend(["sessionId", "turnId", "canvasId", "accepted"]);
    strict(&body, &keys)?;
    let turn = id(&body["turnId"], 48)?;
    let (m, t) = tools::scope(&s, &h, turn, true, true).await?;
    let mut call = model::fetch(&s, &m, &t, id(&body["callId"], 128)?).await?;
    if t.canvas_id != body["canvasId"]
        || t.session_id != body["sessionId"]
        || call.request_id.is_empty()
        || call.session_id != t.session_id
        || !model::identical(&call.quote()?, &body)
        || call.state != "quoted"
    {
        return Err(stale().into());
    }
    let accepted = body["accepted"].as_bool().ok_or_else(invalid)?;
    if accepted {
        if model::quote(&s, &h, &m, &t, &body).await? != call.quote()? {
            return Err(stale().into());
        }
        model::advance(&s, &m, &mut call, "confirmed", "", json!({})).await?;
        runtime::resume(&s, &h, turn);
    } else {
        model::advance(&s, &m, &mut call, "rejected", "", json!({})).await?;
    }
    Ok(ok(json!({"accepted":accepted})))
}

async fn cancel(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &["canvasId", "sessionId", "requestId"])?;
    let m = member(&s, &h, true, false).await?;
    let canvas_id = id(&body["canvasId"], 80)?;
    let sid = session(&s, &m, canvas_id, body["sessionId"].as_str()).await?;
    if db::legacy::is_legacy_session(&sid) {
        return Err(db::legacy::read_only().into());
    }
    let calls = db::calls(s.db.pool(), &m, canvas_id, None, Some(&sid)).await?;
    let Some(mut c) = calls
        .into_iter()
        .rev()
        .find(|c| body["requestId"].is_null() || c.request_id == body["requestId"])
        .filter(|c| !c.terminal())
    else {
        return Ok(ok(json!({"state":"finished"})));
    };
    if matches!(c.state.as_str(), "running" | "tools") {
        let row = model::status(&s, &h, &m, &c).await?;
        let task = c.task_id.clone();
        // 先关闭本轮工具授权，后台已经收到的回复也不能继续改画布。
        model::advance(
            &s,
            &m,
            &mut c,
            "cancelled",
            &task,
            json!({"cancelled":true}),
        )
        .await?;
        if matches!(string(&row["taskStatus"]), "running" | "queued" | "held") {
            let after = tasks::task(&s, &h, &task, "cancel").await?;
            if after["charge"]["status"] == "reserved" || after["taskStatus"] != "cancelled" {
                return Ok(ok(json!({"state":"pending"})));
            }
        }
        return Ok(ok(json!({"state":"stopped"})));
    }
    model::cancel(&s, &h, &m, &mut c).await?;
    Ok(ok(json!({"state":"stopped"})))
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/status", get(status))
        .route(
            "/sessions",
            get(sessions)
                .post(|State(s), h, Json(q)| change(s, h, q, "create"))
                .delete(|State(s), h, Query(q)| change(s, h, q, "delete")),
        )
        .route(
            "/sessions/activate",
            post(|State(s), h, Json(q)| change(s, h, q, "activate")),
        )
        .route("/history", get(history))
        .route("/chat", post(chat))
        .route("/chat/confirm", post(confirm))
        .route("/cancel", post(cancel))
}
