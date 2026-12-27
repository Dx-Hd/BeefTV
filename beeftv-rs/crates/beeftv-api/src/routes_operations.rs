//! Unified operations. Authorization and effect identity are checked before looking up any receipt.
use crate::{
    ApiError, ApiResult, AppState, ok,
    routes_canvas_compat::{
        canvas_row_to_frontend_project, canvas_write_error, notify_canvas_updated,
    },
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{get, post},
};
use beeftv_core::{AppError, ErrorReason, password::sha256_hex};
use beeftv_db::{
    DbError,
    models::CanvasProjectRow,
    repo,
    repo_operations::{self as db, Operation},
};
use beeftv_ops::{
    canvas::{self, text},
    catalog,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;
mod auth;
mod business;
mod clients;
pub(crate) use business::BusinessWrite;
pub(crate) use clients::{guard, hosted_actor};
mod generation;
mod media;
mod queries;
use auth::Actor;
pub(crate) use auth::{client_readonly, owner_matches};
pub(crate) use generation::{approve, next_batch};
type Result<T, E = ApiError> = std::result::Result<T, E>;

fn issue(code: u16, reason: &str, msg: &str) -> ApiError {
    AppError::new(code, msg)
        .with_reason(ErrorReason::Custom(reason.into()))
        .into()
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let field = text(v, key);
    if field.is_empty() {
        return Err(issue(400, "invalid_params", &format!("缺少 {key}")));
    }
    Ok(field)
}
fn db_error(err: DbError) -> ApiError {
    if let DbError::Conflict(msg) = &err {
        let reason = if msg.contains("已经撤销") {
            "already_undone"
        } else if msg.contains("停止撤销") {
            "canvas_changed_since_write"
        } else if msg.contains("操作标识") {
            "idempotency_conflict"
        } else {
            "conflict"
        };
        return issue(409, reason, msg);
    }
    canvas_write_error(err)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .merge(clients::routes())
        .route("/ops", get(discover))
        .route("/ops/clients", get(auth::list).post(auth::register))
        .route("/ops/orders", get(list_orders))
        .route("/ops/orders/{id}/approve", post(approve_order))
        .route("/ops/external-writes", get(external))
        .route("/ops/external-writes/{id}/undo", post(undo_external))
        .route("/ops/{op}", post(dispatch))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
}

async fn discover(actor: Actor) -> ApiResult<Value> {
    let mut ops = catalog::catalog(actor.read_only, actor.mode());
    if actor.kind == "external" {
        ops.retain(|op| business::available_op(&actor, text(op, "id")));
    }
    Ok(ok(json!({"ops":ops,"readOnly":actor.read_only,
        "client":actor.label,"caller":actor.kind,"approvalMode":actor.approval})))
}

pub(crate) async fn orders(s: &AppState, canvas: &str) -> Result<Value> {
    Ok(db::list_orders(s.db.pool(), &s.workspace_id, canvas, "", 1, 50).await?)
}

fn client_id(a: &Actor) -> &str {
    if a.kind == "external" { &a.id } else { "" }
}

async fn list_orders(
    State(s): State<AppState>,
    actor: Actor,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    if actor.kind == "assistant" {
        return Err(issue(403, "scope_denied", "助手不能直接读取外部生成单"));
    }
    Ok(ok(db::list_orders_for_client(
        s.db.pool(),
        &s.workspace_id,
        q.get("canvasId").map_or("", String::as_str),
        "",
        1,
        50,
        client_id(&actor),
    )
    .await?))
}

async fn approve_order(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    if !actor.owner() {
        return Err(issue(
            403,
            "owner_required",
            "批准生成单需要本机 owner 凭据或助手界面确认",
        ));
    }
    Ok(ok(approve(&s, &id, "", "").await?))
}

async fn writes(s: &AppState, a: &Actor, canvas: &str) -> Result<Value> {
    let rows = db::writes(s.db.pool(), &s.workspace_id, canvas, client_id(a)).await?;
    Ok(json!({"writes":rows,"items":rows}))
}
async fn external(
    State(s): State<AppState>,
    actor: Actor,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    if actor.kind == "assistant" {
        return Err(issue(403, "scope_denied", "助手不能读取外部操作记录"));
    }
    Ok(ok(writes(
        &s,
        &actor,
        q.get("canvasId").map_or("", String::as_str),
    )
    .await?))
}

pub(crate) async fn undo_turn(state: &AppState, turn: &str, canvas: &str) -> Result<Value> {
    if turn.trim().is_empty() || canvas.trim().is_empty() {
        return Err(issue(400, "missing_scope", "缺少画布和回合标识"));
    }
    let (receipt, row) = db::undo(
        state.db.pool(),
        &state.workspace_id,
        canvas,
        "",
        turn,
        "",
        None,
    )
    .await
    .map_err(db_error)?;
    if let Some(row) = row {
        notify_canvas_updated(&row)
    }
    Ok(receipt)
}

async fn undo(
    s: &AppState,
    actor: &Actor,
    id: &str,
    canvas: &str,
    operation: Option<&Operation>,
) -> Result<Value> {
    if actor.read_only || actor.kind == "assistant" {
        return Err(issue(403, "permission_denied", "无权撤销外部写入"));
    }
    let client = client_id(actor);
    let (result, row) = db::undo(
        s.db.pool(),
        &s.workspace_id,
        canvas,
        id,
        "",
        client,
        operation,
    )
    .await
    .map_err(db_error)?;
    if let Some(row) = row {
        notify_canvas_updated(&row)
    }
    Ok(result)
}
async fn undo_external(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> ApiResult<Value> {
    let canvas = body
        .as_ref()
        .and_then(|v| v.0["canvasId"].as_str())
        .or_else(|| q.get("canvasId").map(String::as_str))
        .unwrap_or("");
    Ok(ok(undo(&s, &actor, &id, canvas, None).await?))
}

async fn dispatch(
    State(s): State<AppState>,
    actor: Actor,
    Path(op): Path<String>,
    body: Option<Json<Value>>,
) -> ApiResult<Value> {
    let mut body = body.map(|v| v.0).unwrap_or_else(|| json!({}));
    if !body.is_object() {
        return Err(issue(400, "invalid_params", "操作正文应为对象"));
    }
    let params = body
        .get_mut("params")
        .map(Value::take)
        .unwrap_or_else(|| json!({}));
    let projection = body["projectionRevision"].as_i64().filter(|n| *n > 0 && actor.kind == "manual");
    Ok(ok(
        execute(&s, &actor, &op, text(&body, "opId"), params, projection).await?
    ))
}

pub(crate) async fn execute_assistant(
    s: &AppState,
    turn: &str,
    canvas: &str,
    op: &str,
    op_id: &str,
    params: Value,
) -> Result<Value> {
    let key =
        if op != "media.review" && catalog::descriptor(op).is_some_and(|d| d["readOnly"] == true) {
            String::new()
        } else if op == "canvas.task.bind" {
            format!(
                "attach-node:{}:{}:{}",
                required(&params, "taskId")?,
                required(&params, "nodeId")?,
                params["outputIndex"].as_u64().unwrap_or(0)
            )
        } else {
            op_id.to_owned()
        };
    execute(
        s,
        &Actor::assistant(s, turn, canvas).await?,
        op,
        &key,
        params,
        None,
    )
    .await
}

async fn execute(s: &AppState, a: &Actor, op: &str, top_id: &str, mut p: Value, projection: Option<i64>) -> Result<Value> {
    if a.kind == "external" && !business::available_op(a, op) {
        return Err(issue(
            403,
            "scope_denied",
            "此操作需要当前助手轮次或界面确认",
        ));
    }
    let legacy = a.kind == "manual" && op == "canvas.node.create";
    let descriptor = catalog::descriptor(op);
    if !legacy && descriptor.is_none() {
        return Err(issue(501, "unknown_operation", "此操作尚未实现"));
    }
    let readonly = descriptor.is_some_and(|d| d["readOnly"] == true);
    if !readonly && a.read_only {
        return Err(issue(403, "read_only_client", "客户端仅有读取权限"));
    }
    if !p.is_object() {
        return Err(issue(400, "invalid_params", "params 必须是对象"));
    }
    if let Some(mode) = a.mode() {
        if a.turn.is_empty()
            || a.canvas.is_empty()
            || !descriptor.is_some_and(|d| {
                d["assistantModes"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|m| m == mode))
            })
            || p.get("canvasId").is_some_and(|v| v != &a.canvas)
        {
            return Err(issue(403, "scope_denied", "操作越出本轮助手权限或画布"));
        }
        queries::authorize_assistant(s, a, op, &p).await?;
    }
    let field = p.as_object_mut().unwrap().remove("operationId");
    let param_id = field
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if field.is_some() && param_id.is_empty() {
        return Err(issue(400, "invalid_params", "operationId 必须为非空字符串"));
    }
    if !param_id.is_empty() && !top_id.is_empty() && param_id != top_id {
        return Err(issue(
            400,
            "operation_id_conflict",
            "opId 与 operationId 不一致",
        ));
    }
    let mut id = if top_id.is_empty() { param_id } else { top_id }.to_owned();
    if readonly && op != "media.review" && !id.is_empty() {
        return Err(issue(400, "unexpected_op_id", "只读操作不支持 opId"));
    }
    if !readonly && id.is_empty() {
        if a.kind == "manual"
            && !a.owner()
            && matches!(
                op,
                "canvas.node.create"
                    | "canvas.node.delete"
                    | "canvas.node.update"
                    | "canvas.document.commit"
            )
        {
            id = Uuid::new_v4().to_string();
        } else {
            return Err(issue(400, "missing_op_id", "写入必须提供稳定的 opId"));
        }
    }
    if id.len() > 512 || id.chars().any(char::is_control) {
        return Err(issue(400, "invalid_params", "操作标识无效"));
    }
    if let Some(d) = descriptor {
        catalog::validate(&d["params"], &p)?
    }
    if matches!(op, "canvas.task.bind" | "conversation.message.attach") {
        let task = required(&p, "taskId")?;
        let (prefix, field) = if op == "canvas.task.bind" {
            ("attach-node", "nodeId")
        } else {
            ("attach-message", "messageId")
        };
        let target = required(&p, field)?;
        let slot = p["outputIndex"].as_u64().unwrap_or(0);
        if p["outputIndex"].as_i64().is_some_and(|v| v < 0)
            || id != format!("{prefix}:{task}:{target}:{slot}")
        {
            return Err(issue(
                400,
                "effect_identity_mismatch",
                "绑定操作标识与目标不一致",
            ));
        }
        if op == "conversation.message.attach" {
            let mut response = crate::routes_creation::attach(s, id, &p)
                .await?
                .0
                .data
                .ok_or_else(|| issue(500, "missing_receipt", "绑定缺少回执"))?;
            response["caller"] = json!(a.kind);
            return Ok(response);
        }
        p["outputIndex"] = json!(slot);
    }
    p.sort_all_objects();
    let key = Operation {
        user: s.workspace_id.clone(),
        op: op.into(),
        id,
        actor: a.kind.into(),
        client: a.id.clone(),
        label: a.label.clone(),
        turn: a.turn.clone(),
        hash: sha256_hex(&p.to_string()),
    };
    if op == "canvas.task.bind" {
        let (task, output) = queries::check_binding(s, &p).await?;
        return crate::routes_task_bind::op_canvas_task_bind(s, &key, &task, output, &p, projection).await;
    }
    if !readonly && let Some(existing) = db::replay(s.db.pool(), &key).await.map_err(db_error)? {
        return Ok(existing);
    }
    if op == "canvas.external.write.undo" {
        return undo(
            s,
            a,
            required(&p, "writeOpId")?,
            text(&p, "canvasId"),
            Some(&key),
        )
        .await;
    }
    if matches!(
        op,
        "canvas.generation.submit" | "canvas.generation.regenerate"
    ) {
        return generation::submit(s, a, &key, &p).await;
    }
    if !readonly
        && op.starts_with("canvas.")
        && !matches!(op, "canvas.timeline.render" | "canvas.project.export")
    {
        return edit(s, &key, p).await;
    }
    if !readonly && let Some(prior) = db::claim(s.db.pool(), &key).await.map_err(db_error)? {
        return Ok(prior);
    }
    let result = match op {
        "canvas.external.write.list" => writes(s, a, text(&p, "canvasId")).await,
        "canvas.generation.orders" => Ok(db::list_orders_for_client(
            s.db.pool(),
            &s.workspace_id,
            text(&p, "canvasId"),
            text(&p, "status"),
            p["page"].as_i64().unwrap_or(1),
            p["pageSize"].as_i64().unwrap_or(50),
            client_id(a),
        )
        .await?),
        "canvas.generation.propose" => generation::propose(s, a, &key, &p).await,
        "generation.estimate" | "model.catalog" => generation::inspect(s, op, &p).await,
        "canvas.timeline.render" | "canvas.project.export" => media::create(s, &key, &p).await,
        "media.review" => return media::review::execute(s, &key, &p).await,
        _ if op.starts_with("media.") => media::read(s, op, &p).await,
        _ if op.starts_with("skill.") => {
            crate::routes_assistant_skills::operation(s, op, &p, a.kind, &a.turn)
                .await
                .map_err(ApiError::from)
        }
        _ => queries::read(s, op, &p).await,
    };
    if !readonly {
        db::finish(s.db.pool(), &key, result.as_ref().ok()).await?;
    }
    Ok(key.response(result?, false))
}

async fn edit(s: &AppState, op: &Operation, mut p: Value) -> Result<Value> {
    let name = op.op.as_str();
    let canvas = if name == "canvas.create" && text(&p, "canvasId").is_empty() {
        Uuid::new_v4().to_string()
    } else {
        required(&p, "canvasId")?.to_owned()
    };
    let rev = p["expectedRevision"].as_i64().unwrap_or(0);
    if rev < 0 || canvas.len() > 200 || canvas.chars().any(char::is_control) {
        return Err(issue(400, "invalid_params", "画布标识或版本无效"));
    }
    let create = if name == "canvas.create" || (name == "canvas.document.commit" && rev == 0) {
        let src = if name == "canvas.create" {
            &p
        } else {
            &p["document"]
        };
        let title = text(src, "title");
        let mut document = json!({"nodes":[],"connections":[],"viewport":{"x":0,"y":0,"k":1}});
        if let Some(key) = src.get("workspaceProjectId") {
            document["workspaceProjectId"] = key.clone();
        }
        Some(CanvasProjectRow {
            id: canvas.clone(),
            user_id: s.workspace_id.clone(),
            project_id: text(src, "projectId").to_owned(),
            library_folder_id: text(src, "folderId").into(),
            title: if title.is_empty() {
                "未命名画布"
            } else {
                title
            }
            .to_owned(),
            payload_json: document.to_string(),
            revision: 1,
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: String::new(),
        })
    } else {
        None
    };
    if name == "canvas.node.bind_asset" {
        p["bound"] = queries::asset_binding(s, &p).await?;
    }
    if name == "canvas.timeline.update" {
        p["resolvedTimeline"] = media::timeline(s, &p).await?;
    }
    if matches!(
        name,
        "canvas.node.configure" | "canvas.nodes.configure" | "canvas.script.prepare"
    ) {
        generation::validate_models(s, &p).await?;
    }
    let (out, row) = db::edit(s.db.pool(), op, &canvas, Some(rev), create, move |doc| {
        canvas::apply(name, doc, &p, op.actor == "manual")
    })
    .await
    .map_err(db_error)?;
    if let Some(row) = row {
        notify_canvas_updated(&row)
    }
    Ok(out)
}
