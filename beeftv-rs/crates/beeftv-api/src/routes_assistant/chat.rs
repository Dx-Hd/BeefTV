use super::*;
use axum::{
    body::{Body, Bytes},
    response::{IntoResponse, Response},
};
use beeftv_agent::attachments::{self, privacy::Policy};
use beeftv_core::password::sha256_hex;
use std::convert::Infallible;
use tokio::sync::mpsc;
use tokio_stream::{StreamExt, wrappers::ReceiverStream};

pub(super) struct Opened {
    pub turn: Turn,
    rx: mpsc::Receiver<String>,
}

pub(super) fn mode(value: Option<&str>) -> Result<&'static str> {
    match value.unwrap_or("canvas") {
        "read-only" => Ok("read-only"),
        "canvas" => Ok("canvas"),
        "full-access" => Ok("full-access"),
        _ => Err(invalid("助手权限模式无效")),
    }
}
async fn check_text(s: &AppState, req: &AssistantChatInput) -> Result<Policy> {
    if req.message.trim().is_empty() && req.attachments.is_empty() && req.references.is_empty() {
        return Err(invalid("请输入内容或选择参考素材"));
    }
    if req.message.len() > 128 * 1024 || req.selected_node_ids.len() > 128 || req.skills.len() > 32
    {
        return Err(invalid("本轮输入过长"));
    }
    let policy = Policy::for_workspace(&s.db, &s.workspace_id).await?;
    policy.checked(&req.message)?;
    for v in &req.skills {
        for k in ["skillId", "versionId", "contentHash"] {
            policy.checked(id(v, k)?)?;
        }
    }
    for v in req
        .selected_node_ids
        .iter()
        .map(String::as_str)
        .chain([&*req.canvas_id])
        .chain(req.session_id.as_deref())
        .chain(req.request_id.as_deref())
    {
        if v.trim().is_empty() || v.len() > 256 || v.chars().any(char::is_control) {
            return Err(invalid("画布、请求或会话标识无效"));
        }
        policy.checked(v)?;
    }
    Ok(policy)
}

fn request(body: &Bytes) -> Result<AssistantChatInput> {
    if !beeftv_providers::client::validate_json_keys(body) {
        return Err(invalid("助手请求重复字段或格式无效"));
    }
    serde_json::from_slice(body).map_err(|_| invalid("助手请求格式无效"))
}
pub(super) async fn chat(State(s): State<AppState>, body: Bytes) -> Response {
    let admission = match request(&body) {
        Ok(req) => start(&s, req, None, true).await,
        Err(e) => Err(e),
    };
    match admission {
        Err(e) => {
            let mut response = e.into_response();
            response
                .headers_mut()
                .insert("x-beeftv-turn-admission", "rejected".parse().unwrap());
            response
        }
        Ok(opened) => {
            let stream = ReceiverStream::new(opened.rx).map(Ok::<String, Infallible>);
            Response::builder()
                .header("Content-Type", "application/x-ndjson; charset=utf-8")
                .header("Cache-Control", "no-store")
                .header("X-Accel-Buffering", "no")
                .header("x-beeftv-turn-admission", "accepted")
                .body(Body::from_stream(stream))
                .unwrap()
        }
    }
}

fn pins(input: &AssistantChatInput) -> Vec<Value> {
    input.skills.iter().map(|v|json!({"skillId":v["skillId"],"versionId":v["versionId"],"contentHash":v["contentHash"]})).collect()
}
pub(super) fn emit(tx: &mpsc::Sender<String>, value: Value) {
    let _ = tx.try_send(format!("{value}\n"));
}
async fn end(tx: &mpsc::Sender<String>, mut row: Value) {
    if tx.is_closed() {
        return;
    }
    if !text(&row, "reply").is_empty() {
        emit(tx, json!({"type":"text_snapshot","text":row["reply"]}));
    }
    row["type"] = json!("turn_end");
    let _ = tx.send(format!("{row}\n")).await;
}
async fn replay(s: &AppState, t: Turn) -> Result<Opened> {
    let (tx, rx) = mpsc::channel(8);
    emit(
        &tx,
        json!({"type":"session","sessionId":t.session_id,"turnId":t.id,"replayed":true}),
    );
    let c = s.clone();
    let orig = t.clone();
    beeftv_tasks::diagnostics::child(async move {
        let mut t = orig;
        while t.active() && !tx.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            let Ok(updated) = turns::get(c.db.pool(), &t.user_id, &t.id).await else {
                return;
            };
            t = updated;
        }
        if let Ok(mut data) = view(&c, &t).await {
            data["replayed"] = json!(true);
            end(&tx, data).await;
        }
    });
    Ok(Opened { rx, turn: t })
}
pub(super) async fn start(
    s: &AppState,
    mut input: AssistantChatInput,
    continuation: Option<&str>,
    manual: bool,
) -> Result<Opened> {
    runtime::restore(s).await?;
    input.message = input.message.trim().into();
    let policy = check_text(s, &input).await?;
    let permission = mode(input.permission_mode.as_deref())?;
    let req = input
        .request_id
        .clone()
        .unwrap_or_else(|| turns::identity("chat"));
    let canvas = &input.canvas_id;
    let continuation = continuation.unwrap_or_default();
    let mut public = json!({"message":input.message,"attachments":input.attachments,"references":input.references,
        "selectedNodeIds":input.selected_node_ids,"skills":pins(&input),"permissionMode":permission});
    public["userIntent"] = json!(manual);
    public.sort_all_objects();
    let hash = sha256_hex(&public.to_string());
    let pool = s.db.pool();
    let user = &s.workspace_id;
    let raw = s.agent.workspace_ops().get_canvas_raw_json(canvas).await?;
    if let Some(old) = turns::by_request(pool, user, canvas, &req).await? {
        if old.input_hash != hash
            || input.session_id.is_some_and(|id| id != old.session_id)
            || old.continuation_id != continuation
        {
            return Err(conflict("request_conflict", "该请求号已绑定其他任务"));
        }
        return replay(s, old).await;
    }
    if !input.selected_node_ids.is_empty() {
        let doc: Value = serde_json::from_str(&raw.payload_json).map_err(AppError::internal)?;
        if input
            .selected_node_ids
            .iter()
            .any(|id| !array(&doc["nodes"]).iter().any(|n| n["id"] == *id))
        {
            return Err(conflict(
                "selection_changed",
                "选择的节点已变化，请重新选择",
            ));
        }
    }
    let prepared = attachments::prepare(
        s.agent.workspace_ops(),
        canvas,
        &input.attachments,
        &input.references,
    )
    .await?;
    public["attachments"] = json!(prepared.attachments);
    public["references"] = json!(prepared.references);
    if policy.cleaned(&public) != public {
        return Err(invalid("请移除引用中的敏感内容"));
    }
    let session = s
        .agent
        .resolve_or_create_chat_session(canvas, input.session_id.as_deref(), &input.message)
        .await?;
    let (t, new) = turns::begin(
        pool,
        turns::Admission {
            user,
            canvas,
            session: &session.id,
            request: &req,
            host_turn: None,
            hash: &hash,
            permission,
            body: &public,
            continuation,
        },
    )
    .await?;
    if !new {
        return replay(s, t).await;
    }
    let (tx, rx) = mpsc::channel(128);
    emit(
        &tx,
        json!({"type":"session","sessionId":session.id,"turnId":t.id,"requestId":req}),
    );
    let (guard, cancel) = s.agent.track_turn(&t).await;
    let state = s.clone();
    let turn = t.clone();
    beeftv_tasks::diagnostics::child(async move {
        let guard = guard;
        let mut data = json!({"reply":"","toolCalls":[],"reasoning":[],"change":null,"error":null,"cancelled":false});
        let outcome = host::perform(&state, &turn, prepared, policy, &tx, cancel, &mut data).await;
        let status = match outcome {
            Ok(()) => "completed",
            Err(error) => {
                let reason = match &error.0.reason {
                    ErrorReason::Custom(r) => r.to_owned(),
                    _ => {
                        if error.0.status >= 500 {
                            "host_error".into()
                        } else {
                            "invalid_request".into()
                        }
                    }
                };
                if reason == "turn_interrupted" {
                    data["cancelled"] = json!(true);
                    data["errorReason"] = json!(reason);
                    "cancelled"
                } else {
                    data["error"] = json!(error.0.public_message());
                    data["errorReason"] = json!(reason);
                    "failed"
                }
            }
        };
        let result = turns::finish(state.db.pool(), &turn, status, &data).await;
        drop(guard);
        if let Ok(row) = result {
            state.agent.publish_message(&row).await;
            if let Ok(saved) = turns::get(state.db.pool(), &turn.user_id, &turn.id).await
                && let Ok(row) = view(&state, &saved).await
            {
                end(&tx, row).await;
                return;
            }
        }
        let outputs = repo_operations::turn_outputs(
            state.db.pool(),
            &turn.user_id,
            &turn.session_id,
            &turn.id,
            false,
        )
        .await
        .unwrap_or_default();
        end(&tx,json!({"turnId":turn.id,"sessionId":turn.session_id,"reply":data["reply"],"outputs":outputs,
            "error":"保存轮次回执失败，请重新读取历史","errorReason":"turn_persistence_failed","cancelled":false})).await;
    });
    Ok(Opened { turn: t, rx })
}
pub(super) async fn steer(State(s): State<AppState>, body: Bytes) -> ApiResult<Value> {
    let input = request(&body)?;
    let policy = check_text(&s, &input).await?;
    let session = input
        .session_id
        .as_deref()
        .ok_or_else(|| invalid("请指定正在运行的会话"))?;
    let t = turns::active(s.db.pool(), &s.workspace_id, &input.canvas_id, session)
        .await?
        .filter(|t| {
            t.status == "running" && input.request_id.as_ref().is_none_or(|r| r == &t.request_id)
        })
        .ok_or_else(|| conflict("no_active_turn", "没有可补充的运行中轮次"))?;
    if input
        .permission_mode
        .as_ref()
        .is_some_and(|m| m != &t.permission_mode)
    {
        return Err(invalid("补充指令不能改变轮次权限"));
    }
    let more = attachments::prepare(
        s.agent.workspace_ops(),
        &input.canvas_id,
        &input.attachments,
        &input.references,
    )
    .await?;
    let mut item = json!({"message":input.message,"attachments":more.attachments,"references":more.references,"skills":[]});
    if policy.cleaned(&item) != item {
        return Err(invalid("补充内容中包含敏感信息"));
    }
    if !input.skills.is_empty() {
        let binding = skill_context::supplement(
            &s.db,
            &s.workspace_id,
            &t.canvas_id,
            session,
            &t.id,
            &pins(&input),
        )
        .await?;
        item["skills"] = json!(binding.pins)
    }
    turns::steer(s.db.pool(), &t, item).await?;
    Ok(ok(json!({"accepted":true,"turnId":t.id})))
}
