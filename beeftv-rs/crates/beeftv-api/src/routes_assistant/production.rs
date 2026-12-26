use super::*;

async fn owned_order(
    s: &AppState,
    turn: &str,
    proposal: &str,
    body: &Value,
) -> Result<(Turn, Value)> {
    let canvas = id(body, "canvasId")?;
    let t = source(s, turn, canvas).await?;
    if t.output()?["undone"] == true {
        return Err(conflict("turn_undone", "此轮已撤销"));
    }
    if t.intent_revoked {
        return Err(conflict("continuation_intent_changed", "制作提议已失效"));
    }
    let order = repo_operations::order(s.db.pool(), &s.workspace_id, proposal).await?;
    if order["canvasId"] != canvas
        || order["sourceTurnId"] != turn
        || !matches!(order["status"].as_str(), Some("pending" | "submitted"))
    {
        return Err(conflict("production_revoked", "此提议已失效，请重新确认"));
    }
    Ok((t, order))
}

pub(super) async fn check(
    State(s): State<AppState>,
    Path((turn, pid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let (t, order) = owned_order(&s, &turn, &pid, &body).await?;
    let canvas = s
        .agent
        .workspace_ops()
        .get_canvas_raw_json(&t.canvas_id)
        .await?;
    if order["status"] != "pending"
        || order["canvasRevision"] != canvas.revision
        || order["modelConfigRevision"]
            != beeftv_core::model_config::load(s.db.data_dir())?.revision
    {
        return Err(conflict(
            "production_changed",
            "画布、模型或原生成单已改变，请刷新后重试",
        ));
    }
    Ok(ok(json!({"runnable":true,"order":order})))
}
pub(super) async fn orders(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let canvas = q.get("canvasId").map_or("", String::as_str);
    if !canvas.is_empty() {
        s.agent.workspace_ops().get_canvas_raw_json(canvas).await?;
    }
    Ok(ok(routes_operations::orders(&s, canvas).await?))
}
fn match_request(body: &Value, order: &Value) -> Result<()> {
    if body["nodeIds"] != order["nodeIds"]
        || body["kind"] != order["kind"]
        || (body.get("targets").is_some_and(|v| !v.is_null())
            && body["targets"] != order["targetViews"])
        || body.get("continuePlan").is_some_and(|v| !v.is_boolean())
    {
        return Err(conflict("production_changed", "生成目标与确认方案不一致"));
    }
    Ok(())
}

async fn submit(
    s: &AppState,
    proposal: &str,
    t: &Turn,
    order: &Value,
    advance: bool,
) -> Result<Value> {
    // Save the intent before the atomic approval. Without a matching task it can never wake.
    let entry = if advance {
        Some(follow::arm(s.db.pool(), t, order).await?)
    } else {
        None
    };
    let mut data = routes_operations::approve(s, proposal, &t.id, &t.canvas_id).await?;
    if let Some(entry) = entry {
        data["continuationId"] = json!(entry.id);
        if data["order"].is_object() {
            data["order"]["continuationId"] = json!(entry.id);
        }
        runtime::watch(s.clone(), entry);
    }
    Ok(data)
}

pub(super) async fn confirm(
    State(s): State<AppState>,
    h: HeaderMap,
    Path((turn, pid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    assistant_access::require_ui(&s, &h)?;
    let (t, order) = owned_order(&s, &turn, &pid, &body).await?;
    match_request(&body, &order)?;
    let advance = body["continuePlan"] == true
        || !array(&body["targets"]).is_empty()
        || !array(&order["productionNodeIds"]).is_empty();
    Ok(ok(submit(&s, &pid, &t, &order, advance).await?))
}
pub(super) async fn approve(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(pid): Path<String>,
) -> ApiResult<Value> {
    assistant_access::require_ui(&s, &h)?;
    let order = repo_operations::order(s.db.pool(), &s.workspace_id, &pid).await?;
    let turn = text(&order, "sourceTurnId");
    if turn.is_empty() {
        return Ok(ok(routes_operations::approve(&s, &pid, "", "").await?));
    }
    let (t, checked) = owned_order(&s, turn, &pid, &order).await?;
    let advance = !array(&checked["productionNodeIds"]).is_empty();
    Ok(ok(submit(&s, &pid, &t, &checked, advance).await?))
}

pub(super) async fn arm(State(s): State<AppState>, Json(body): Json<Value>) -> ApiResult<Value> {
    let (t, order) = owned_order(
        &s,
        id(&body, "sourceTurnId")?,
        id(&body, "proposalId")?,
        &body,
    )
    .await?;
    if t.session_id != id(&body, "sessionId")? {
        return Err(invalid("续作会话与原轮次不匹配"));
    }
    match_request(&body, &order)?;
    let c = follow::arm(s.db.pool(), &t, &order).await?;
    let data = c.view()?;
    runtime::watch(s, c);
    Ok(ok(data))
}
pub(super) async fn manifest(
    State(s): State<AppState>,
    Path(cid): Path<String>,
    Json(body): Json<follow::Manifest>,
) -> ApiResult<Value> {
    follow::manifest(s.db.pool(), &s.workspace_id, &cid, body).await?;
    let c = follow::get(s.db.pool(), &s.workspace_id, &cid).await?;
    runtime::watch(s, c);
    Ok(ok(json!({"accepted":true})))
}
pub(super) async fn list(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let canvas = q
        .get("canvasId")
        .filter(|c| !c.is_empty())
        .ok_or_else(|| invalid("请指定画布"))?;
    let sid = q
        .get("sessionId")
        .filter(|c| !c.is_empty())
        .map(String::as_str);
    if let Some(sid) = sid {
        session(&s, canvas, sid).await?;
    } else {
        s.agent.workspace_ops().get_canvas_raw_json(canvas).await?;
    }
    let rows = follow::open(s.db.pool(), &s.workspace_id, Some(canvas), sid).await?;
    let items = rows
        .iter()
        .map(follow::Entry::view)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(ok(json!(items)))
}
pub(super) async fn cancel(State(s): State<AppState>, Json(body): Json<Value>) -> ApiResult<Value> {
    let (canvas, sid) = (id(&body, "canvasId")?, id(&body, "sessionId")?);
    session(&s, canvas, sid).await?;
    let ids = follow::cancel(s.db.pool(), &s.workspace_id, canvas, sid).await?;
    for id in &ids {
        s.agent.cancel_chat(Some(canvas), Some(sid), Some(id)).await;
    }
    Ok(ok(json!({"cancelled":!ids.is_empty(),"count":ids.len()})))
}
