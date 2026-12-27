//! 只有已验证的成员可提交团队模型任务。所有场景复用同一套去重、预留和交付回执。
mod batch_status;
mod media;
mod upscale;
use crate::{
    ApiError, ApiResult, AppState, access::SystemModels, ok,
    routes_team_workspace::resolve_active_team_and_member,
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::{AppError, Result};
use beeftv_db::{
    models::{CanvasProjectRow, TeamMemberRow},
    repo,
    repo_team_ledger::jobs::{self, Lookup, Order, Record, Snapshot, Submission},
};
use beeftv_domain::pricing::Kind;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn invalid() -> AppError {
    AppError::bad_request("生成参数或画布节点不完整")
}
fn stale() -> AppError {
    AppError::conflict("画布、模型、引用或积分费率已变化，请重新报价")
}
fn missing() -> AppError {
    AppError::not_found("未找到团队任务")
}
fn value<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("").trim()
}
fn key<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    let s = value(v, k);
    if s.is_empty() || s.len() > 160 || s.chars().any(char::is_control) || v[k] != s {
        return Err(invalid());
    }
    Ok(s)
}
fn hash(v: &Value) -> String {
    hex::encode(Sha256::digest(v.to_string().as_bytes()))
}
fn strict(v: &Value, keys: &[&str]) -> Result<()> {
    if !v
        .as_object()
        .is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
    {
        return Err(invalid());
    }
    Ok(())
}
async fn actor(s: &AppState, h: &HeaderMap, write: bool) -> Result<TeamMemberRow> {
    if h.get_all("authorization").iter().count() != 1 {
        return Err(AppError::unauthorized("需要团队成员会话"));
    }
    let (_, m) = resolve_active_team_and_member(s, h).await?;
    if write && !matches!(m.role.as_str(), "admin" | "owner" | "editor" | "member") {
        return Err(AppError::forbidden("没有团队创作权限"));
    }
    Ok(m)
}
async fn canvas(
    s: &AppState,
    m: &TeamMemberRow,
    body: &Value,
    confirm: bool,
) -> Result<CanvasProjectRow> {
    let row = repo::get_canvas_project(s.db.pool(), &m.team_id, key(body, "canvasId")?)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("团队画布不存在"))?;
    if confirm && body["canvasRevision"] != row.revision {
        return Err(stale());
    }
    Ok(row)
}
fn visible(m: &TeamMemberRow, row: &Record, write: bool) -> Result<()> {
    if m.id != row.member_id && (write || !matches!(m.role.as_str(), "owner" | "admin")) {
        return Err(missing());
    }
    Ok(())
}
fn db_error(e: impl Into<ApiError>) -> AppError {
    e.into().0
}
fn receipt(rows: &[Record], replayed: bool) -> Result<Value> {
    let first = rows.first().ok_or_else(missing)?;
    let charges = rows
        .iter()
        .map(|row| row.charge().map_err(db_error))
        .collect::<Result<Vec<_>>>()?;
    if !first.batch {
        return Ok(json!({"charge":charges[0],"replayed":replayed}));
    }
    let points = charges
        .iter()
        .filter_map(|c| c["points"].as_i64())
        .sum::<i64>();
    Ok(json!({"charges":charges,"points":points,"replayed":replayed}))
}
async fn replay(
    s: &AppState,
    m: &TeamMemberRow,
    op: &str,
    digest: &str,
    scene: &str,
    batch: bool,
) -> Result<Option<Value>> {
    let rows = jobs::operation(s.db.pool(), &m.team_id, op)
        .await
        .map_err(db_error)?;
    if rows.is_empty() {
        return Ok(None);
    }
    if rows.iter().any(|r| {
        r.request_hash != digest || r.member_id != m.id || r.scene != scene || r.batch != batch
    }) {
        return Err(AppError::conflict("该操作号已用于另一项生成"));
    }
    receipt(&rows, true).map(Some)
}
async fn commit(s: &AppState, sub: Submission) -> Result<Value> {
    let (rows, replayed) = jobs::submit(s.db.pool(), sub).await.map_err(db_error)?;
    s.worker.notify();
    receipt(&rows, replayed)
}
async fn find(s: &AppState, m: &TeamMemberRow, key: Lookup<'_>) -> Result<Snapshot> {
    jobs::snapshot(s.db.pool(), &m.team_id, key)
        .await
        .map_err(db_error)?
        .ok_or_else(missing)
}
fn details(m: &TeamMemberRow, snapshot: &Snapshot) -> Result<Value> {
    let row = &snapshot.job;
    visible(m, row, false)?;
    let charge = row.charge().map_err(db_error)?;
    let t = &snapshot.task;
    let input: Value = serde_json::from_str(&t.input_json).unwrap_or_default();
    let result: Value = serde_json::from_str(&t.result_json).unwrap_or_default();
    Ok(
        json!({"charge":charge,"scene":row.scene,"requestHash":row.request_hash,"metadata":input["teamAi"],
        "result":result,"taskStatus":t.status,"progress":t.progress,"error":t.error,"errorCode":t.error_code,
        "outcome":t.disposition().0,"canvasRevision":snapshot.canvas_revision,"upscale":input["upscale"]}),
    )
}
pub(crate) async fn lookup(s: &AppState, h: &HeaderMap, operation: &str) -> Result<Option<Value>> {
    let m = actor(s, h, false).await?;
    let Some(snapshot) = jobs::snapshot(s.db.pool(), &m.team_id, Lookup::Operation(operation))
        .await
        .map_err(db_error)?
    else {
        return Ok(None);
    };
    visible(&m, &snapshot.job, snapshot.job.scene != "workflow")?;
    Ok(Some(details(&m, &snapshot)?))
}
async fn act(s: &AppState, m: &TeamMemberRow, snapshot: Snapshot, action: &str) -> Result<Value> {
    let row = &snapshot.job;
    let id = &row.task_id;
    let pool = s.db.pool();
    let team = &m.team_id;
    visible(
        m,
        row,
        action != "status" && !(action == "cancel" && row.scene == "workflow"),
    )?;
    if action == "status" {
        return details(m, &snapshot);
    }
    let t = &snapshot.task;
    match action {
        "cancel" => {
            if matches!(
                t.status.as_str(),
                "queued" | "running" | "held" | "text_replay"
            ) {
                repo::cancel_task(pool, team, id).await.map_err(db_error)?;
                s.worker.cancel(id).await;
            }
        }
        "recover" => {
            if !matches!(t.status.as_str(), "queued" | "running" | "succeeded") {
                if row.charge().map_err(db_error)?["status"] != "reserved" {
                    return Err(stale());
                }
                repo::requeue_task(pool, team, t, true)
                    .await
                    .map_err(db_error)?;
                s.worker.notify();
            }
        }
        "dispatch" => {
            jobs::dispatch(pool, team, &m.id, id)
                .await
                .map_err(db_error)?;
            s.worker.notify();
        }
        _ => return Err(invalid()),
    }
    let updated = find(s, m, Lookup::Task(id)).await?;
    details(m, &updated)
}
pub(crate) async fn task(s: &AppState, h: &HeaderMap, id: &str, action: &str) -> Result<Value> {
    let m = actor(s, h, action != "status").await?;
    let snapshot = find(s, &m, Lookup::Task(id)).await?;
    act(s, &m, snapshot, action).await
}
pub(crate) async fn text_models(s: &AppState, h: &HeaderMap) -> Result<Value> {
    actor(s, h, false).await?;
    crate::routes_pricing::catalog(s)
        .await?
        .team_models(&s.db, true)
        .await
}
fn model<'a>(list: &'a Value, key: &str, kind: &str) -> Result<&'a Value> {
    list["models"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["modelKey"] == key && m["capability"] == kind)
        .ok_or_else(|| AppError::conflict("当前团队未启用该模型或对应费率"))
}
fn make_task(
    s: &AppState,
    c: &CanvasProjectRow,
    m: &Value,
    prompt: &str,
    mut input: Value,
) -> Result<repo::CreateTaskInput> {
    let model = value(m, "modelKey");
    let kind = value(m, "capability");
    let (channel, id) = model.split_once("::").ok_or_else(invalid)?;
    let task_type = format!("team_{kind}");
    if !input.is_object() {
        return Err(invalid());
    }
    input["mode"] = json!(kind);
    if !input["config"].is_object() {
        input["config"] = json!({});
    }
    let cfg = &mut input["config"];
    cfg["model"] = json!(id);
    cfg["channelId"] = json!(channel);
    cfg["interfaceType"] = m["protocol"].clone();
    cfg["apiFormat"] = m["protocol"].clone();
    if channel == "beeftv" {
        input["config"]["credentialRef"] = json!("beeftv");
        beeftv_tasks::worker::bind_managed_task(
            &SystemModels::directory(s),
            &task_type,
            model,
            &mut input,
        )?;
    }
    Ok(repo::CreateTaskInput {
        project_id: c.id.clone(),
        client_operation_id: None,
        task_type,
        prompt: prompt.into(),
        operation: "generate".into(),
        provider: channel.into(),
        model: model.into(),
        input_json: input.to_string(),
    })
}
pub(crate) async fn submit_text(s: &AppState, h: &HeaderMap, body: Value) -> Result<Value> {
    let m = actor(s, h, true).await?;
    let scene = key(&body, "scene")?;
    let op = key(&body, "operationId")?;
    let digest = key(&body, "requestHash")?;
    if !matches!(scene, "text" | "storyboard" | "assistant") {
        return Err(invalid());
    }
    if let Some(v) = replay(s, &m, op, digest, scene, false).await? {
        return Ok(v);
    }
    let c = canvas(s, &m, &body, true).await?;
    let models = text_models(s, h).await?;
    let selected = model(&models, value(&body, "modelKey"), "text")?;
    let max = body["maxOutputTokens"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    if body["configRevision"] != selected["configRevision"]
        || body["rateRevision"] != selected["rateRevision"]
        || body["points"] != selected["pointsPerCall"]
        || max > selected["maxOutputTokens"].as_i64().unwrap_or_default()
    {
        return Err(stale());
    }
    let mut input = body["input"].clone();
    if !input.is_object() || value(&body, "prompt").is_empty() {
        return Err(invalid());
    }
    input["maxOutputTokens"] = json!(max);
    let task = make_task(s, &c, selected, value(&body, "prompt"), input)?;
    let item = Order {
        node: key(&body, "nodeId")?.into(),
        copy_of: None,
        pricing: json!({"modelKey":selected["modelKey"],
        "rateRevision":selected["rateRevision"],"points":selected["pointsPerCall"],"kind":"text"}),
        setting: Kind::Text.key().into(),
        config_revision: selected["configRevision"].as_i64().ok_or_else(stale)?,
        task,
        bind: body["bind"] == true,
        held: scene == "assistant" && body["reserveOnly"] == true,
    };
    commit(
        s,
        Submission {
            canvas: c,
            member: m.id,
            scene: scene.into(),
            operation: op.into(),
            digest: digest.into(),
            items: vec![item],
            hosted: s.security.require_auth,
            batch: false,
        },
    )
    .await
}
pub(crate) async fn submit_transcription(
    s: &AppState,
    h: &HeaderMap,
    body: Value,
) -> Result<Value> {
    let m = actor(s, h, true).await?;
    let op = key(&body, "operationId")?;
    let digest = key(&body, "requestHash")?;
    let scene = "transcription";
    if let Some(v) = replay(s, &m, op, digest, scene, false).await? {
        return Ok(v);
    }
    let c = canvas(s, &m, &body, true).await?;
    let rates = Kind::Transcription.load(&s.db).await?;
    let price = rates["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["modelId"] == body["modelKey"])
        .and_then(|r| r["pointsPerMinute"].as_i64())
        .ok_or_else(stale)?;
    let speech = &body["input"]["speech"];
    let samples = speech["receipt"]["samples"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    let points = samples
        .checked_mul(price)
        .and_then(|n| n.checked_add(959999))
        .ok_or_else(invalid)?
        / 960000;
    if body["points"] != points
        || body["rateRevision"] != rates["revision"]
        || speech["teamId"] != m.team_id
        || speech["memberId"] != m.id
        || speech["model"] != body["modelKey"]
        || speech["canvasId"] != c.id
        || speech["nodeId"] != body["nodeId"]
    {
        return Err(stale());
    }
    let task = repo::CreateTaskInput {
        project_id: c.id.clone(),
        client_operation_id: None,
        task_type: "team_transcription".into(),
        prompt: String::new(),
        operation: "transcribe".into(),
        provider: "beeftv".into(),
        model: value(&body, "modelKey").into(),
        input_json: body["input"].to_string(),
    };
    let order = Order {
        node: key(&body, "nodeId")?.into(),
        copy_of: None,
        pricing: json!({"modelKey":body["modelKey"],"rateRevision":rates["revision"],
        "points":points,"kind":scene,"durationMs":body["durationMs"]}),
        setting: Kind::Transcription.key().into(),
        config_revision: body["configRevision"].as_i64().ok_or_else(invalid)?,
        task,
        bind: false,
        held: false,
    };
    commit(
        s,
        Submission {
            canvas: c,
            member: m.id,
            scene: scene.into(),
            operation: op.into(),
            digest: digest.into(),
            items: vec![order],
            hosted: s.security.require_auth,
            batch: false,
        },
    )
    .await
}

pub(crate) async fn quote_media(s: &AppState, h: &HeaderMap, body: Value) -> Result<Value> {
    media::process(s, h, body, false, false, "workflow").await
}
pub(crate) async fn submit_media(s: &AppState, h: &HeaderMap, body: Value) -> Result<Value> {
    media::process(s, h, body, true, false, "workflow").await
}
async fn status(
    s: AppState,
    h: HeaderMap,
    id: String,
    by_charge: bool,
    action: &str,
) -> ApiResult<Value> {
    let m = actor(&s, &h, action != "status").await?;
    let key = if by_charge {
        Lookup::Charge(&id)
    } else {
        Lookup::Task(&id)
    };
    let snapshot = find(&s, &m, key).await?;
    let upscale_status = snapshot.job.scene == "upscale" && action == "status" && !by_charge;
    if !upscale_status && !matches!(snapshot.job.scene.as_str(), "media" | "workflow" | "text") {
        return Err(missing().into());
    }
    let mut out = act(&s, &m, snapshot, action).await?;
    out.as_object_mut().unwrap().retain(|k, _| {
        matches!(
            k.as_str(),
            "charge" | "taskStatus" | "progress" | "outcome" | "error" | "errorCode"
        )
    });
    Ok(ok(out))
}
pub(crate) fn routes() -> crate::ApiRoutes {
    let mut router = crate::ApiRoutes::new();
    for (path, confirm, batch) in [
        ("quote", false, false),
        ("submit", true, false),
        ("batch/quote", false, true),
        ("batch/submit", true, true),
    ] {
        router = router.route(
            &format!("/team/generation/{path}"),
            post(
                move |State(s): State<AppState>, h: HeaderMap, Json(b): Json<Value>| async move {
                    let v = media::process(&s, &h, b, confirm, batch, "media").await?;
                    Ok::<_, ApiError>(ok(v))
                },
            ),
        );
    }
    for (path, action) in [
        ("cancel", "cancel"),
        ("recover-delivery", "recover"),
        ("recover-original", "recover"),
    ] {
        router = router.route(
            &format!("/team/generation/task/{{id}}/{path}"),
            post(move |State(s), h, Path(id)| status(s, h, id, false, action)),
        );
    }
    router
        .route("/team/generation/batch/status", post(batch_status::read))
        .route(
            "/team/generation/{id}",
            get(|State(s), h, Path(id)| status(s, h, id, true, "status")),
        )
        .route(
            "/team/generation/task/{id}",
            get(|State(s), h, Path(id)| status(s, h, id, false, "status")),
        )
        .merge(upscale::routes())
}
