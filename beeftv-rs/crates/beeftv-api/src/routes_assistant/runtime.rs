use super::*;
use beeftv_core::password::sha256_hex;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use std::time::Duration;

pub(crate) async fn restore(s: &AppState) -> Result<()> {
    s.agent
        .restored
        .get_or_try_init(|| async {
            turns::recover(s.db.pool(), &s.workspace_id).await?;
            let entries = follow::open(s.db.pool(), &s.workspace_id, None, None).await?;
            for job in entries {
                watch(s.clone(), job)
            }
            Ok::<_, DbError>(())
        })
        .await?;
    Ok(())
}

pub(super) fn watch(s: AppState, entry: follow::Entry) {
    if entry.state != "waiting"
        || !s
            .agent
            .watches
            .lock()
            .is_ok_and(|mut active| active.insert(entry.id.clone()))
    {
        return;
    }
    beeftv_tasks::diagnostics::child(async move {
        let mut delay = 250;
        loop {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            let pool = s.db.pool();
            if pool.is_closed() {
                break;
            }
            let current = follow::get(pool, &s.workspace_id, &entry.id).await;
            match current {
                Ok(e) if e.state == "waiting" => {}
                Err(DbError::Sqlx(_)) => {
                    delay = 2500;
                    continue;
                }
                _ => break,
            }
            if let Ok(order) =
                repo_operations::order(pool, &s.workspace_id, &entry.proposal_id).await
                && order["status"] == "submitted"
                && !array(&order["productionNodeIds"]).is_empty()
            {
                match routes_operations::next_batch(
                    &s,
                    &entry.proposal_id,
                    &entry.source_turn_id,
                    &entry.canvas_id,
                    &entry.id,
                )
                .await
                {
                    Ok(updated) if updated["complete"] == true => {}
                    Ok(_) => {
                        delay = 750;
                        continue;
                    }
                    Err(e) if e.0.status >= 500 => {
                        delay = 2500;
                        continue;
                    }
                    Err(_) => {
                        let _ = follow::abort(pool, &s.workspace_id, &entry.id).await;
                        break;
                    }
                }
            }
            match follow::claim(pool, &entry).await {
                Ok(Some(c)) => {
                    let input = AssistantChatInput {
                        canvas_id: c.canvas_id.clone(),
                        selected_node_ids: serde_json::from_str(&c.node_json).unwrap_or_default(),
                        session_id: Some(c.session_id.clone()),
                        request_id: Some(c.request_id.clone()),
                        message: c.message.clone(),
                        permission_mode: Some(c.permission_mode.clone()),
                        ..Default::default()
                    };
                    if chat::start(&s, input, Some(&c.id), false).await.is_err() {
                        let _ = follow::abort(pool, &s.workspace_id, &entry.id).await;
                    }
                    break;
                }
                Ok(None) => delay = (delay + 300).min(2500),
                Err(DbError::Sqlx(_)) => delay = 2500,
                Err(_) => {
                    let _ = follow::abort(pool, &s.workspace_id, &entry.id).await;
                    break;
                }
            }
        }
        if let Ok(mut active) = s.agent.watches.lock() {
            active.remove(&entry.id);
        }
    });
}

pub(super) async fn verify(
    State(s): State<AppState>,
    Path(cid): Path<String>,
    Json(v): Json<Value>,
) -> ApiResult<Value> {
    follow::verify(
        s.db.pool(),
        &s.workspace_id,
        &cid,
        id(&v, "turnId")?,
        id(&v, "sessionId")?,
    )
    .await?;
    Ok(ok(json!({"allowed":true})))
}
async fn state(s: &AppState, t: &Turn) -> Result<Value> {
    let canvas = s
        .agent
        .workspace_ops()
        .get_canvas_raw_json(&t.canvas_id)
        .await?;
    let revoked = t.intent_revoked
        || t.seq
            <= turns::context(s.db.pool(), &s.workspace_id, &t.session_id)
                .await?
                .0
        || t.output()?["undone"] == true
        || (!t.continuation_id.is_empty()
            && follow::get(s.db.pool(), &s.workspace_id, &t.continuation_id)
                .await?
                .state
                == "cancelled");
    Ok(
        json!({"permissionMode":t.permission_mode,"turnId":t.id,"sessionId":t.session_id,
        "canvasId":t.canvas_id,"open":t.active()&&!revoked,"revision":canvas.revision,"continuationRevoked":revoked}),
    )
}

pub(super) async fn read(State(s): State<AppState>, Path(turn): Path<String>) -> ApiResult<Value> {
    Ok(ok(state(
        &s,
        &turns::get(s.db.pool(), &s.workspace_id, &turn).await?,
    )
    .await?))
}

pub(super) async fn begin(State(s): State<AppState>, Json(v): Json<Value>) -> ApiResult<Value> {
    restore(&s).await?;
    let mut v = v;
    v.sort_all_objects();
    let turn = id(&v, "turnId")?;
    let canvas = id(&v, "canvasId")?;
    let mode = chat::mode(v["permissionMode"].as_str())?;
    let session = s
        .agent
        .resolve_or_create_chat_session(canvas, v["sessionId"].as_str(), "内置助手")
        .await?;
    let (t,_)=turns::begin(s.db.pool(),turns::Admission{
        user:&s.workspace_id,canvas,session:&session.id,request:&format!("host-{turn}"),host_turn:Some(turn),
        hash:&sha256_hex(&v.to_string()),permission:mode,body:&json!({"message":"","selectedNodeIds":[],"attachments":[],"references":[],"skills":[],"host":true}),continuation:""}).await?;
    Ok(ok(state(&s, &t).await?))
}
pub(super) async fn complete(
    State(s): State<AppState>,
    Path(turn): Path<String>,
) -> ApiResult<Value> {
    let mut t = turns::get(s.db.pool(), &s.workspace_id, &turn).await?;
    if t.input()?["host"] != true {
        return Err(AppError::forbidden("该轮由当前服务直接管理").into());
    }
    if t.active() {
        let msg = turns::finish(s.db.pool(), &t, "completed", &t.output()?).await?;
        s.agent.publish_message(&msg).await;
        t.status = "completed".into();
    }
    Ok(ok(state(&s, &t).await?))
}

async fn validate_native(
    s: &AppState,
    current: &Turn,
    origin: &Turn,
    source: &Value,
    record: bool,
) -> Result<()> {
    if current.session_id != origin.session_id
        || current.canvas_id != origin.canvas_id
        || current.scope_rev != origin.scope_rev
        || !current.active()
        || source["canvasId"] != current.canvas_id
        || origin.seq > current.seq
        || state(s, current).await?["open"] != true
    {
        return Err(AppError::forbidden("素材不属于本次会话").into());
    }
    let mut source = source.clone();
    source.sort_all_objects();
    let hash = sha256_hex(&source.to_string());
    if !record && !turns::pin_source(s.db.pool(), origin, &hash, false).await? {
        return Err(AppError::forbidden("当前会话未授权该素材").into());
    }
    let rid = id(&source, "resourceId")?;
    let version = id(&source, "version")?;
    let pinned = origin.input()?;
    if record
        && !array(&pinned["attachments"])
            .iter()
            .any(|a| a["resourceId"] == rid)
    {
        let canvas = s
            .agent
            .workspace_ops()
            .get_canvas_raw_json(&current.canvas_id)
            .await?;
        let doc: Value = serde_json::from_str(&canvas.payload_json).map_err(AppError::internal)?;
        if !array(&doc["nodes"]).iter().any(|n| {
            n["id"] == source["nodeId"] && n["metadata"]["storageKey"] == format!("resource:{rid}")
        }) {
            return Err(AppError::forbidden("原画布未引用该素材").into());
        }
    }
    if !text(&source, "assetId").is_empty() {
        let asset =
            beeftv_db::repo::get_asset(s.db.pool(), &s.workspace_id, text(&source, "assetId"))
                .await?
                .ok_or_else(|| AppError::not_found("历史素材不存在"))?;
        let v: Value = serde_json::from_str(&asset.payload_json).map_err(AppError::internal)?;
        if v["resourceId"] != rid
            && v["storageKey"] != format!("resource:{rid}")
            && v["metadata"]["storageKey"] != format!("resource:{rid}")
        {
            return Err(conflict("stale_media_version", "历史素材已改变"));
        }
    }
    let resp = crate::routes_resources::serve_resource(s, rid, &HeaderMap::new(), true).await?;
    if !resp.status().is_success() {
        return Err(conflict("stale_media_version", "历史媒体不可用"));
    }
    let mut stream = resp.into_body().into_data_stream();
    let mut digest = Sha256::new();
    let mut total = 0;
    while let Some(data) = stream.next().await {
        let bytes = data.map_err(AppError::internal)?;
        total += bytes.len();
        if total > 256 << 20 {
            return Err(invalid("历史媒体过大"));
        }
        digest.update(&bytes)
    }
    if total == 0 || hex::encode(digest.finalize()) != version {
        return Err(conflict(
            "stale_media_version",
            "历史素材已变化，请重新添加",
        ));
    }
    if record && !turns::pin_source(s.db.pool(), origin, &hash, true).await? {
        return Err(conflict("scope_changed", "会话已改变"));
    }
    Ok(())
}

pub(super) async fn bind_session(
    State(s): State<AppState>,
    Path(turn): Path<String>,
    Json(v): Json<Value>,
) -> ApiResult<Value> {
    let t = turns::get(s.db.pool(), &s.workspace_id, &turn).await?;
    if id(&v, "sessionId")? != t.session_id {
        return Err(conflict("session_mismatch", "轮次已绑定其他会话"));
    }
    if let Some(src) = v.get("source").filter(|v| !v.is_null()) {
        let cur = turns::get(s.db.pool(), &s.workspace_id, id(&v, "currentTurnId")?).await?;
        validate_native(&s, &cur, &t, src, true).await?;
    }
    Ok(ok(json!({"bound":true,"sessionId":t.session_id})))
}
pub(super) async fn native_history(
    State(s): State<AppState>,
    Path(turn): Path<String>,
    Json(v): Json<Value>,
) -> ApiResult<Value> {
    let t = turns::get(s.db.pool(), &s.workspace_id, &turn).await?;
    let prior = turns::get(s.db.pool(), &s.workspace_id, id(&v, "originTurnId")?).await?;
    if id(&v, "sessionId")? != t.session_id {
        return Err(AppError::forbidden("历史会话不匹配").into());
    }
    validate_native(&s, &t, &prior, &v["source"], false).await?;
    Ok(ok(json!({"source":v["source"]})))
}
