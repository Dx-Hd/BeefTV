//! 报价不扣费，确认后按调用号冻结积分。已发送的调用只能核对原任务。
use super::{
    ai::assistant::{self as db, Call, Turn},
    canvas,
    generation::{checked, digest, id, invalid, owned, pricing, stale, strict, string},
    tools::scope,
};
use crate::{ApiError, ApiResult, AppState, ok, team_generation as tasks};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::models::TeamMemberRow;
use chrono::Utc;
use serde_json::{Value, json};
use std::time::Duration;

type Result<T> = std::result::Result<T, ApiError>;
pub(super) const FIELDS: [&str; 7] = [
    "callId",
    "modelKey",
    "canvasRevision",
    "configRevision",
    "rateRevision",
    "points",
    "maxOutputTokens",
];

pub(super) fn operation(call: &Call) -> String {
    format!("assistant-{}", digest(&json!([call.turn_id, call.call_id])))
}

pub(super) async fn fetch(s: &AppState, m: &TeamMemberRow, t: &Turn, call: &str) -> Result<Call> {
    db::calls(s.db.pool(), m, &t.canvas_id, Some(&t.turn_id), None)
        .await?
        .into_iter()
        .find(|c| c.call_id == call)
        .ok_or_else(|| AppError::not_found("未找到当前助手调用").into())
}

pub(super) async fn quote(
    s: &AppState,
    h: &HeaderMap,
    m: &TeamMemberRow,
    t: &Turn,
    req: &Value,
) -> Result<Value> {
    let key = id(&req["modelKey"], 320)?;
    let call = id(&req["callId"], 128)?;
    let (row, _) = canvas(s, m, &t.canvas_id).await?;
    if req["canvasRevision"] != row.revision {
        return Err(stale().into());
    }
    let (rev, rate) = pricing(s, h, key, checked(&req["maxOutputTokens"])?).await?;
    Ok(
        json!({"callId":call,"modelKey":key,"canvasRevision":row.revision,"configRevision":rev,"rateRevision":rate["rateRevision"],
        "points":rate["points"],"maxOutputTokens":rate["maxOutputTokens"],"state":"quoted"}),
    )
}

pub(super) async fn create(
    s: &AppState,
    m: &TeamMemberRow,
    t: &Turn,
    request: Value,
    q: Value,
    request_id: &str,
) -> Result<Call> {
    let c = Call {
        turn_id: t.turn_id.clone(),
        call_id: id(&q["callId"], 128)?.to_owned(),
        session_id: t.session_id.clone(),
        request_id: request_id.into(),
        hash: digest(&json!([t.turn_id, t.session_id, request_id, request, q])),
        request_json: request.to_string(),
        quote_json: q.to_string(),
        state: "quoted".into(),
        task_id: String::new(),
        result_json: "{}".into(),
        created_at: Utc::now().to_rfc3339(),
    };
    if db::record(s.db.pool(), m, t, &c).await? {
        Ok(c)
    } else {
        fetch(s, m, t, &c.call_id).await
    }
}

pub(super) fn identical(q: &Value, asserted: &Value) -> bool {
    FIELDS
        .iter()
        .all(|k| !q[*k].is_null() && q[*k] == asserted[*k])
}

pub(super) async fn advance(
    s: &AppState,
    m: &TeamMemberRow,
    c: &mut Call,
    state: &str,
    task: &str,
    result: Value,
) -> Result<()> {
    db::advance(s.db.pool(), m, c, state, task, &result).await?;
    c.state = state.into();
    c.task_id = task.into();
    c.result_json = result.to_string();
    Ok(())
}

pub(super) async fn submit(
    s: &AppState,
    h: &HeaderMap,
    m: &TeamMemberRow,
    t: &Turn,
    c: &mut Call,
    input: Value,
    hold: bool,
) -> Result<()> {
    let q = c.quote()?;
    if c.state == "confirmed" {
        if quote(s, h, m, t, &q).await? != q {
            return Err(stale().into());
        }
        advance(s, m, c, "submitting", "", json!({})).await?;
    }
    if c.state != "submitting" {
        return Err(stale().into());
    }
    let req = c.input()?;
    let op = operation(c);
    let job = json!({
        "scene":"assistant","operationId":op,"requestHash":c.hash,"canvasId":t.canvas_id,"nodeId":t.turn_id,
        "canvasRevision":q["canvasRevision"],"configRevision":q["configRevision"],"rateRevision":q["rateRevision"],
        "points":q["points"],"modelKey":q["modelKey"],"maxOutputTokens":q["maxOutputTokens"],
        "prompt":if req["message"].is_string(){string(&req["message"])}else{string(&req["prompt"])},
        "input":input,"bind":false,"reserveOnly":hold
    });
    let res = match tasks::submit_text(s, h, job).await {
        Ok(v) => v,
        Err(err) => {
            // 提交响应丢失时按同一操作号查单。只有能证明未入账时才标记失败。
            if let Some(row) = tasks::lookup(s, h, &op).await? {
                owned(&row, m, "assistant")?;
                if row["requestHash"] != c.hash {
                    return Err(stale().into());
                }
                row
            } else {
                advance(
                    s,
                    m,
                    c,
                    "failed",
                    "",
                    json!({"error":"未提交，请重新核对画布、费率和余额"}),
                )
                .await?;
                return Err(err.into());
            }
        }
    };
    let task = id(&res["charge"]["taskId"], 128)?;
    advance(
        s,
        m,
        c,
        if hold { "reserved" } else { "running" },
        task,
        json!({}),
    )
    .await?;
    Ok(())
}

pub(super) async fn status(
    s: &AppState,
    h: &HeaderMap,
    m: &TeamMemberRow,
    c: &Call,
) -> Result<Value> {
    let row = tasks::task(s, h, &c.task_id, "status").await?;
    owned(&row, m, "assistant")?;
    if row["requestHash"] != c.hash
        || row["charge"]["nodeId"] != c.turn_id
        || row["charge"]["operationId"] != operation(c)
    {
        return Err(stale().into());
    }
    Ok(row)
}

fn state(status: &Value) -> &'static str {
    match (
        string(&status["taskStatus"]),
        string(&status["charge"]["status"]),
    ) {
        ("held" | "queued", "reserved") => "ready",
        ("running", "reserved") => "sending",
        ("succeeded", "settled") => "received",
        (_, "refunded") => "not_sent",
        _ => "unknown",
    }
}

pub(super) async fn wait(
    s: &AppState,
    h: &HeaderMap,
    m: &TeamMemberRow,
    c: &Call,
) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            let row = status(s, h, m, c).await?;
            match state(&row) {
                "received" => return Ok(row["result"].clone()),
                "ready" | "sending" => tokio::time::sleep(Duration::from_millis(150)).await,
                "not_sent" => return Err(AppError::conflict("模型请求未完成，积分已退回").into()),
                _ => return Err(AppError::conflict("原模型调用需要核对，请勿重复发送").into()),
            }
        }
    })
    .await
    .map_err(|_| AppError::conflict("原模型调用仍在进行中，请稍后核对"))?
}

pub(super) async fn cancel(
    s: &AppState,
    h: &HeaderMap,
    m: &TeamMemberRow,
    c: &mut Call,
) -> Result<()> {
    if c.state == "cancelled" {
        return Ok(());
    }
    if c.terminal() || c.state == "submitting" || c.state == "tools" {
        return Err(stale().into());
    }
    let task = c.task_id.clone();
    if !task.is_empty() {
        let row = status(s, h, m, c).await?;
        if state(&row) != "ready" {
            return Err(AppError::conflict("原调用已发送，不能撤回预留").into());
        }
        let row = tasks::task(s, h, &task, "cancel").await?;
        if row["taskStatus"] != "cancelled" || row["charge"]["status"] != "refunded" {
            return Err(stale().into());
        }
    }
    advance(s, m, c, "cancelled", &task, json!({"cancelled":true})).await
}

fn canonical(req: &Value, t: &Turn) -> Result<Value> {
    strict(
        req,
        &[
            "sessionId",
            "callId",
            "modelKey",
            "prompt",
            "wire",
            "canvasRevision",
            "maxOutputTokens",
        ],
    )?;
    if !req["sessionId"].is_null() && req["sessionId"] != t.session_id {
        return Err(stale().into());
    }
    let prompt = string(&req["prompt"]);
    if req["wire"].is_null() {
        if prompt.is_empty() || prompt.len() > 1024 * 1024 {
            return Err(invalid().into());
        }
        return Ok(json!({"prompt":prompt,"canonical":null}));
    }
    if !prompt.is_empty() || t.session_id.is_empty() || req["sessionId"] != t.session_id {
        return Err(invalid().into());
    }
    let wire = &req["wire"];
    strict(
        wire,
        &[
            "model",
            "messages",
            "max_tokens",
            "max_completion_tokens",
            "stream",
            "stream_options",
            "store",
            "n",
        ],
    )?;
    if wire["model"] != string(&req["modelKey"]).rsplit("::").next().unwrap_or("")
        || !wire["n"].is_null() && wire["n"] != 1
        || wire["store"] == true
    {
        return Err(invalid().into());
    }
    for key in ["max_tokens", "max_completion_tokens"] {
        if !wire[key].is_null() && wire[key] != req["maxOutputTokens"] {
            return Err(stale().into());
        }
    }
    let messages = wire["messages"]
        .as_array()
        .filter(|v| (1..=128).contains(&v.len()))
        .ok_or_else(invalid)?;
    for msg in messages {
        strict(msg, &["role", "content"])?;
        if !matches!(string(&msg["role"]), "user" | "assistant" | "system")
            || string(&msg["content"]).is_empty()
        {
            return Err(invalid().into());
        }
    }
    let last = messages
        .iter()
        .rev()
        .find(|msg| msg["role"] == "user")
        .ok_or_else(invalid)?;
    Ok(json!({"prompt":last["content"],"canonical":{"messages":messages}}))
}

async fn proposal(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
    Json(req): Json<Value>,
) -> ApiResult<Value> {
    let (m, t) = scope(&s, &h, &turn, true, true).await?;
    let normalized = canonical(&req, &t)?;
    let q = quote(&s, &h, &m, &t, &req).await?;
    let call = create(
        &s,
        &m,
        &t,
        json!({"request":req,"prompt":normalized["prompt"]}),
        q,
        "",
    )
    .await?;
    let mut q = call.quote()?;
    q["state"] = json!(match call.state.as_str() {
        "confirmed" => "confirmed_unreserved",
        "quoted" => "quoted",
        _ => "reserved",
    });
    Ok(ok(q))
}

async fn manual(
    s: AppState,
    h: HeaderMap,
    turn: String,
    body: Value,
    action: &str,
) -> Result<Response> {
    strict(&body, &["request", "confirmation"])?;
    let (m, t) = scope(&s, &h, &turn, true, true).await?;
    let req = &body["request"];
    let mut c = fetch(&s, &m, &t, id(&req["callId"], 128)?).await?;
    if !c.request_id.is_empty() || c.input()?["request"] != *req {
        return Err(stale().into());
    }
    let mut q = c.quote()?;
    if !identical(&q, &body["confirmation"]) {
        return Err(stale().into());
    }
    if action == "confirm" {
        if quote(&s, &h, &m, &t, req).await? != q {
            return Err(stale().into());
        }
        if c.state == "quoted" {
            advance(&s, &m, &mut c, "confirmed", "", json!({})).await?;
        }
        if c.state != "confirmed" {
            return Err(stale().into());
        }
        q["state"] = json!("confirmed_unreserved");
        return Ok(ok(q).into_response());
    }
    let replay = !c.task_id.is_empty();
    if action == "reserve" && matches!(c.state.as_str(), "confirmed" | "submitting") {
        let normalized = canonical(req, &t)?;
        let input = json!({"teamAi":{"callId":c.call_id},"agentRequests":{"canonical":normalized["canonical"]}});
        submit(&s, &h, &m, &t, &mut c, input, true).await?;
    }
    if c.task_id.is_empty() {
        return Err(stale().into());
    }
    let row = status(&s, &h, &m, &c).await?;
    if action == "reserve" {
        return Ok(ok(json!({"taskId":c.task_id,"callId":c.call_id,"points":q["points"],"state":state(&row),"replayed":replay})).into_response());
    }
    let task = c.task_id.clone();
    if !matches!(c.state.as_str(), "reserved" | "running" | "completed") {
        return Err(stale().into());
    }
    let replay = state(&row) == "received";
    if row["taskStatus"] == "held" {
        if quote(&s, &h, &m, &t, req).await? != q {
            return Err(stale().into());
        }
        tasks::task(&s, &h, &task, "dispatch").await?;
    }
    let result = wait(&s, &h, &m, &c).await?;
    if c.state != "completed" {
        advance(&s, &m, &mut c, "completed", &task, json!({})).await?;
    }
    let message =
        json!({"role":"assistant","content":result["text"],"tool_calls":result["toolCalls"]});
    let mut response = if req["wire"]["stream"] == true {
        let chunk = json!({"id":task,"object":"chat.completion.chunk","choices":[{"index":0,"delta":message,"finish_reason":"stop"}]});
        (
            [("content-type", "text/event-stream")],
            format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        )
            .into_response()
    } else {
        Json(json!({"id":task,"object":"chat.completion","choices":[{"index":0,"message":message,"finish_reason":"stop"}]})).into_response()
    };
    if replay {
        response.headers_mut().insert(
            "x-assistant-replayed",
            axum::http::HeaderValue::from_static("true"),
        );
    }
    Ok(response)
}

async fn calls(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
) -> ApiResult<Value> {
    let (m, t) = scope(&s, &h, &turn, false, false).await?;
    if t.read_only {
        return Ok(ok(db::legacy::model_info(s.db.pool(), &m, &turn).await?));
    }
    let mut records = vec![];
    for c in db::calls(s.db.pool(), &m, &t.canvas_id, Some(&turn), None).await? {
        if c.task_id.is_empty() {
            continue;
        }
        let row = status(&s, &h, &m, &c).await?;
        records.push(json!({"callId":c.call_id,"modelKey":row["charge"]["modelKey"],"points":row["charge"]["points"],
            "state":state(&row),"chargeStatus":row["charge"]["status"]}));
    }
    Ok(ok(json!({"calls":records})))
}
async fn release(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(turn): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    strict(&body, &["callId"])?;
    let (m, t) = scope(&s, &h, &turn, true, true).await?;
    let mut c = fetch(&s, &m, &t, id(&body["callId"], 128)?).await?;
    if c.task_id.is_empty() || !c.request_id.is_empty() {
        return Err(stale().into());
    }
    cancel(&s, &h, &m, &mut c).await?;
    Ok(ok(
        json!({"callId":c.call_id,"taskId":c.task_id,"points":c.quote()?["points"],"state":"not_sent","replayed":false}),
    ))
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/turns/{turn}/model/calls", get(calls))
        .route("/turns/{turn}/model/quote", post(proposal))
        .route(
            "/turns/{turn}/model/confirm-quote",
            post(|State(s), h, Path(turn), Json(b)| manual(s, h, turn, b, "confirm")),
        )
        .route(
            "/turns/{turn}/model/reserve",
            post(|State(s), h, Path(turn), Json(b)| manual(s, h, turn, b, "reserve")),
        )
        .route(
            "/turns/{turn}/model/dispatch",
            post(|State(s), h, Path(turn), Json(b)| manual(s, h, turn, b, "dispatch")),
        )
        .route("/turns/{turn}/model/cancel", post(release))
}
