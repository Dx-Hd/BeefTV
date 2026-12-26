use super::*;
use crate::repo::{self, CreateTaskBindingInput, CreateTaskInput};

pub async fn invalidate_turn_orders(
    db: &mut SqliteConnection,
    user: &str,
    turn: &str,
) -> Result<(), DbError> {
    let time = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE operation_generation_orders SET status='rejected',updated_at=?3,
            order_json=json_set(order_json,'$.status','rejected','$.updatedAt',?3)
        WHERE user_id=?1 AND turn_id=?2 AND status='pending'",
    )
    .bind(user)
    .bind(turn)
    .bind(time)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn valid_turn(
    db: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    turn: &str,
    complete: bool,
) -> Result<(), DbError> {
    if turn.is_empty() {
        return Ok(());
    }
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_turns t
        JOIN rs_assistant_context c ON c.session_id=t.session_id AND c.user_id=t.user_id
        AND c.canvas_id=t.canvas_id AND c.scope_rev=t.scope_rev
        WHERE t.user_id=? AND t.canvas_id=? AND t.id=? AND t.permission_mode!='read-only' AND t.intent_revoked=0
        AND coalesce(json_extract(t.output_json,'$.undone'),0)=0 AND
        CASE WHEN ? THEN t.status='completed' ELSE t.status IN ('running','finalizing','completed') END)")
        .bind(user).bind(canvas).bind(turn).bind(complete).fetch_one(db).await?;
    if !valid {
        return Err(DbError::Forbidden(
            "助手轮次未完成、授权失效或当前会话已切换".into(),
        ));
    }
    Ok(())
}

pub async fn propose(pool: &SqlitePool, op: &Operation, order: &Value) -> Result<Value, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let canvas = order["canvasId"]
        .as_str()
        .ok_or_else(|| DbError::Invalid("缺少画布".into()))?;
    valid_turn(&mut tx, &op.user, canvas, &op.turn, false).await?;
    let saved=sqlx::query("INSERT OR IGNORE INTO operation_generation_orders
        (user_id,id,actor,client_id,turn_id,canvas_id,status,order_json,created_at,updated_at)
        SELECT ?1,?2,?3,?4,?5,?6,'pending',?7,?8,?8 FROM canvas_projects WHERE user_id=?1 AND id=?6 AND revision=?9")
        .bind(&op.user).bind(order["proposalId"].as_str()).bind(&op.actor).bind(&op.client).bind(&op.turn)
        .bind(canvas).bind(order.to_string()).bind(Utc::now().to_rfc3339()).bind(order["canvasRevision"].as_i64())
        .execute(&mut *tx).await?;
    if saved.rows_affected() != 1 {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT order_json FROM operation_generation_orders
             WHERE user_id=? AND id=? AND actor=? AND client_id=?",
        )
        .bind(&op.user)
        .bind(order["proposalId"].as_str())
        .bind(&op.actor)
        .bind(&op.client)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(raw) = value
            && !op.id.is_empty()
        {
            let existing = parse(&raw)?;
            if existing["requestHash"] == op.hash {
                return Ok(existing);
            }
        }
        return Err(DbError::Conflict("画布或请求已变化，请重新生成报价".into()));
    }
    tx.commit().await?;
    Ok(order.clone())
}

pub async fn request_regeneration(
    pool: &SqlitePool,
    op: &Operation,
    order: &Value,
) -> Result<Value, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(prior) = lookup(&mut tx, op).await? {
        return Ok(prior);
    }
    let id = order["proposalId"]
        .as_str()
        .ok_or_else(|| DbError::Invalid("缺少生成单".into()))?;
    let changed=sqlx::query("UPDATE operation_generation_orders SET order_json=json_set(order_json,
        '$.regenerate',json('true'),'$.updatedAt',?4),updated_at=?4 WHERE user_id=?1 AND id=?2 AND actor='external'
        AND client_id=?3 AND status='pending' AND json_extract(order_json,'$.approvalMode')='ask'")
        .bind(&op.user).bind(id).bind(&op.client).bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("生成单已失效或审批状态已变化".into()));
    }
    let result = json!({"canvasId":order["canvasId"],"orderId":id,"proposalId":id,"approvalMode":"ask",
        "status":"pending_approval","approvalRequired":true,"regenerate":true,"nodeIds":order["nodeIds"],
        "nextAction":{"operation":format!("beeftv approve {id}"),"approval":"owner-required","proposalId":id}});
    record(&mut tx, op, Some(&result)).await?;
    tx.commit().await?;
    Ok(op.response(result, false))
}

pub async fn order(pool: &SqlitePool, user: &str, id: &str) -> Result<Value, DbError> {
    let raw = sqlx::query_scalar::<_, String>(
        "SELECT order_json FROM operation_generation_orders WHERE user_id=? AND id=?",
    )
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| DbError::NotFound("生成单不存在".into()))?;
    parse(&raw)
}

pub async fn list_orders(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    status: &str,
    page: i64,
    size: i64,
) -> Result<Value, DbError> {
    list_orders_for_client(pool, user, canvas, status, page, size, "").await
}
pub async fn list_orders_for_client(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    status: &str,
    page: i64,
    size: i64,
    client: &str,
) -> Result<Value, DbError> {
    let page = page.clamp(1, 1000000);
    let size = if size <= 0 { 50 } else { size.min(100) };
    // A historical Go authorization cannot authorize a Rust submission. Keep
    // only the user-visible summary in list results, outside the approval store.
    let filter = "FROM (
        SELECT id,canvas_id,status,order_json,created_at FROM operation_generation_orders WHERE user_id=?1 AND (?4='' OR (actor='external' AND client_id=?4))
        UNION ALL
        SELECT substr(a.op_id,18),a.payload_hash,
            CASE WHEN a.status='order:submitted' THEN 'submitted' ELSE 'rejected' END,
            json_object('proposalId',substr(a.op_id,18),'orderId',substr(a.op_id,18),
                'canvasId',a.payload_hash,'legacy',json('true'),'readOnly',json('true'),
                'legacyStatus',substr(a.status,7),
                'status',CASE WHEN a.status='order:submitted' THEN 'submitted' ELSE 'rejected' END,
                'callerKind',coalesce(a.caller_kind,'external'),
                'kind',json_extract(a.result_json,'$.kind'),'model',json_extract(a.result_json,'$.model'),
                'modelKey',json_extract(a.result_json,'$.modelKey'),
                'nodeIds',(SELECT json_group_array(i.value) FROM json_each(a.result_json,'$.nodeIds') i WHERE i.type='text'),
                'taskIds',(SELECT json_group_array(t.id) FROM json_each(a.result_json,'$.taskIds') i
                     JOIN tasks t ON t.id=i.value AND t.user_id=a.user_id WHERE i.type='text'),
                'createdAt',a.created_at,'updatedAt',a.updated_at),
            a.created_at
        FROM agent_op_records a WHERE ?4='' AND a.user_id=?1 AND a.op='canvas.generation.order'
        AND substr(a.op_id,1,17)='generation-order:' AND length(a.op_id)>17
        AND a.status IN ('order:submitted','order:pending','order:approved')
        AND CASE WHEN json_valid(a.result_json) THEN json_extract(a.result_json,'$.canvasId')=a.payload_hash ELSE 0 END
        AND NOT EXISTS(SELECT 1 FROM operation_generation_orders n WHERE n.user_id=a.user_id AND n.id=substr(a.op_id,18))
    ) WHERE (?2='' OR canvas_id=?2) AND (?3='' OR status=?3)";
    let mut tx = pool.begin().await?;
    let total = sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) {filter}"))
        .bind(user)
        .bind(canvas)
        .bind(status)
        .bind(client)
        .fetch_one(&mut *tx)
        .await?;
    let data = sqlx::query_scalar::<_, String>(&format!(
        "SELECT order_json {filter} ORDER BY created_at DESC,id LIMIT ?5 OFFSET ?6"
    ))
    .bind(user)
    .bind(canvas)
    .bind(status)
    .bind(client)
    .bind(size)
    .bind((page - 1) * size)
    .fetch_all(&mut *tx)
    .await?;
    let values = data
        .iter()
        .map(|item| parse(item))
        .collect::<Result<Vec<_>, _>>()?;
    tx.commit().await?;
    Ok(json!({"orders":values,"page":page,"pageSize":size,"total":total,"hasMore":page*size<total}))
}

pub fn submitted(order: &Value) -> Value {
    json!({"orderId":order["orderId"],"proposalId":order["proposalId"],"canvasId":order["canvasId"],
        "taskIds":order["taskIds"],"status":order["status"],"approvalMode":order["approvalMode"],
        "revision":order["submittedRevision"],"order":order})
}

pub async fn submit_order(
    pool: &SqlitePool,
    op: &Operation,
    order: &Value,
    approved_by: &str,
    regenerate: bool,
    jobs: Vec<(String, CreateTaskInput)>,
    continuation: Option<(&str, i64)>,
) -> Result<(Value, Option<CanvasProjectRow>), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(prior) = lookup(&mut tx, op).await? {
        return Ok((prior, None));
    }
    let proposal = order["proposalId"].as_str().unwrap_or_default();
    let record_row = sqlx::query(
        "SELECT order_json,turn_id,canvas_id,status FROM operation_generation_orders
        WHERE user_id=? AND id=?",
    )
    .bind(&op.user)
    .bind(proposal)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| DbError::NotFound("生成单不存在".into()))?;
    let mut saved = parse(record_row.try_get("order_json")?)?;
    if saved["status"] == "submitted" && continuation.is_none() {
        let response = submitted(&saved);
        record(&mut tx, op, Some(&response)).await?;
        tx.commit().await?;
        return Ok((op.response(response, true), None));
    }
    let turn = record_row.try_get::<&str, _>("turn_id")?;
    let canvas = record_row.try_get::<&str, _>("canvas_id")?;
    let mut accepted = saved["submittedNodeIds"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if saved != *order || jobs.is_empty() || jobs.len() > 8 {
        return Err(DbError::Conflict(
            "生成单状态或目标已变化，请重新确认".into(),
        ));
    }
    if let Some((cid, _)) = continuation {
        let allowed=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM rs_assistant_continuations
             WHERE id=? AND user_id=? AND source_turn_id=? AND proposal_id=? AND canvas_id=? AND state='waiting')")
              .bind(cid).bind(&op.user).bind(turn).bind(proposal).bind(canvas).fetch_one(&mut *tx).await?;
        if !allowed
            || turn.is_empty()
            || saved["status"] != "submitted"
            || op.turn != turn
            || op.actor != "manual"
        {
            return Err(DbError::Forbidden("续作授权已经失效".into()));
        }
    } else if saved["status"] != "pending"
        || saved["nodeIds"]
            .as_array()
            .is_none_or(|nodes| nodes.len() != jobs.len())
    {
        return Err(DbError::Conflict("生成单不在待批准状态".into()));
    }
    if (!turn.is_empty() || saved["approvalMode"] == "ask") && op.actor != "manual" {
        return Err(DbError::Forbidden("当前生成单需要人工批准".into()));
    }
    valid_turn(&mut tx, &op.user, canvas, turn, true).await?;
    let row = repo_canvas::read_in(&mut tx, &op.user, canvas)
        .await?
        .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    let expected = continuation
        .map(|(_, r)| r)
        .or_else(|| saved["canvasRevision"].as_i64());
    if expected != Some(row.revision) {
        return Err(DbError::Conflict("画布版本已变更，请重新核价".into()));
    }
    let mut doc = document(&row)?;
    let mut tasks = saved["taskIds"].as_array().cloned().unwrap_or_default();
    let stamp = Utc::now().to_rfc3339();
    if continuation.is_none() {
        saved["approvedBy"] = json!(approved_by);
        saved["approvedAt"] = json!(stamp);
        saved["status"] = json!("approved");
        sqlx::query("UPDATE operation_generation_orders SET status='approved',order_json=? WHERE user_id=? AND id=? AND status='pending'")
       .bind(saved.to_string()).bind(&op.user).bind(proposal).execute(&mut *tx).await?;
    }
    for (index, (node_id, mut request)) in jobs.into_iter().enumerate() {
        if (continuation.is_none() && saved["nodeIds"][index] != node_id)
            || (continuation.is_some()
                && !saved["productionNodeIds"]
                    .as_array()
                    .is_some_and(|items| items.contains(&json!(node_id))))
            || accepted.iter().any(|v| v == &node_id)
        {
            return Err(DbError::Conflict("生成目标与原单不一致或已提交".into()));
        }
        accepted.push(json!(node_id));
        let node = doc["nodes"]
            .as_array_mut()
            .and_then(|n| n.iter_mut().find(|v| v["id"] == node_id))
            .ok_or_else(|| DbError::NotFound("目标节点已删除".into()))?;
        let meta = &mut node["metadata"];
        if meta.is_null() {
            *meta = json!({})
        }
        if !meta.is_object() {
            return Err(DbError::Invalid("节点参数无效".into()));
        }
        let running:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM task_bindings b JOIN tasks t ON t.id=b.task_id
           AND b.user_id=t.user_id WHERE b.user_id=? AND b.canvas_project_id=? AND b.node_id=? AND t.status IN ('queued','running','held'))")
           .bind(&op.user).bind(canvas).bind(&node_id).fetch_one(&mut *tx).await?;
        if running {
            return Err(DbError::Conflict("此节点已有进行中的任务".into()));
        }
        let prior = meta["taskId"].as_str().unwrap_or_default();
        if !prior.is_empty() {
            let status = sqlx::query_scalar::<_, String>(
                "SELECT status FROM tasks WHERE user_id=? AND id=?",
            )
            .bind(&op.user)
            .bind(prior)
            .fetch_optional(&mut *tx)
            .await?;
            if !regenerate
                || !matches!(
                    status.as_deref(),
                    Some("failed" | "cancelled" | "succeeded")
                )
            {
                return Err(DbError::Conflict(
                    "目标节点已有原任务，请核对状态后按原地重做流程提交".into(),
                ));
            }
        }
        if regenerate {
            for key in [
                "content",
                "storageKey",
                "assetId",
                "resourceId",
                "generationTaskId",
                "taskId",
                "taskError",
                "taskOutcome",
            ] {
                meta.as_object_mut().unwrap().remove(key);
            }
        }
        ensure_owned_references(
            &mut tx,
            &op.user,
            &Value::Null,
            &parse(&request.input_json)?,
        )
        .await?;
        let operation = format!("proposal:{proposal}:{node_id}");
        request.client_operation_id = Some(operation.clone());
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=? AND client_operation_id=?)",
        )
        .bind(&op.user)
        .bind(&operation)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(DbError::Conflict("生成请求已存在，请查询原任务".into()));
        }
        let binding = CreateTaskBindingInput {
            task_id: String::new(),
            canvas_project_id: canvas.to_owned(),
            node_id,
            target_type: "canvas_node".into(),
            target_field: "result".into(),
        };
        let task = repo::enqueue_in(&mut tx, &op.user, request, &op.hash, vec![binding]).await?;
        meta["taskId"] = json!(task.id);
        meta["taskStatus"] = json!("queued");
        meta["status"] = json!("generating");
        tasks.push(json!(task.id));
    }
    let updated = repo_canvas::save_in(
        &mut tx,
        &op.user,
        canvas,
        None,
        Some(doc.to_string()),
        Some(row.revision),
        "automatic",
    )
    .await?
    .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    saved["taskIds"] = json!(tasks);
    saved["status"] = json!("submitted");
    saved["regenerate"] = json!(regenerate);
    saved["submittedNodeIds"] = json!(accepted);
    if let Some((cid, _)) = continuation {
        saved["continuationId"] = json!(cid)
    }
    saved["submittedRevision"] = json!(updated.revision);
    saved["updatedAt"] = json!(stamp);
    sqlx::query("UPDATE operation_generation_orders SET status='submitted',order_json=?,updated_at=? WHERE user_id=? AND id=?")
        .bind(saved.to_string()).bind(&stamp).bind(&op.user).bind(proposal).execute(&mut *tx).await?;
    if op.actor == "external" {
        history::track(&mut tx, op, &updated, Some(document(&row)?)).await?
    }
    let response = submitted(&saved);
    record(&mut tx, op, Some(&response)).await?;
    tx.commit().await?;
    Ok((op.response(response, false), Some(updated)))
}
