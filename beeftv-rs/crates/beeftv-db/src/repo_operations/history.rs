use super::*;
use std::collections::{BTreeMap, BTreeSet};
fn changed() -> DbError {
    DbError::Conflict("画布在操作后又有相关改动，为保护后续编辑已停止撤销".into())
}

fn items<'a>(doc: &'a Value, key: &str) -> BTreeMap<&'a str, &'a Value> {
    doc[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| Some((v["id"].as_str()?, v)))
        .collect()
}

fn diff(a: &Value, b: &Value, key: &str) -> [Vec<String>; 3] {
    let old = items(a, key);
    let new = items(b, key);
    let mut changes: [Vec<String>; 3] = Default::default();
    for (id, item) in &new {
        if !old.contains_key(id) {
            changes[0].push((*id).to_owned())
        } else if old[id] != *item {
            changes[1].push((*id).to_owned())
        }
    }
    for id in old.keys() {
        if !new.contains_key(id) {
            changes[2].push((*id).to_owned())
        }
    }
    changes
}

fn meta(v: &Value) -> Value {
    let mut obj = v.as_object().cloned().unwrap_or_default();
    for key in [
        "nodes",
        "connections",
        "revision",
        "createdAt",
        "updatedAt",
        "viewport",
        "remoteContentHash",
        "timeline",
    ] {
        obj.remove(key);
    }
    Value::Object(obj)
}

pub(super) async fn track(
    db: &mut SqliteConnection,
    op: &Operation,
    row: &CanvasProjectRow,
    before: Option<Value>,
) -> Result<(), DbError> {
    let after = document(row)?;
    let old = before.as_ref().unwrap_or(&Value::Null);
    let [added, updated, deleted] = diff(old, &after, "nodes");
    let [edges, edited_edges, removed] = diff(old, &after, "connections");
    let mut refs = Vec::new();
    let mut ids = Vec::new();
    let previous = items(old, "nodes");
    let next = items(&after, "nodes");
    for (kind, names) in [
        ("created", &added),
        ("updated", &updated),
        ("deleted", &deleted),
    ] {
        for id in names {
            let Some(node) = next.get(id.as_str()).or_else(|| previous.get(id.as_str())) else {
                continue;
            };
            ids.push(id);
            refs.push(json!({"id":id,"type":node["type"],"title":node["title"],"change":kind}));
        }
    }
    let now = Utc::now().to_rfc3339();
    let summary = if before.is_none() {
        format!("新建画布 {}", row.title)
    } else if !ids.is_empty() {
        format!(
            "新增 {} 个节点，修改 {} 个，删除 {} 个",
            added.len(),
            updated.len(),
            deleted.len()
        )
    } else if old["timeline"] != after["timeline"] {
        "更新时间线".into()
    } else if !edges.is_empty() || !removed.is_empty() {
        "调整连线".into()
    } else {
        "更新画布".into()
    };
    let public = json!({"opId":op.id,"op":op.op,"canvasId":row.id,"callerKind":op.actor,"clientId":op.client,
        "clientLabel":op.label,"turnId":op.turn,"revisionBefore":old["revision"].as_i64().unwrap_or(0),
        "revisionAfter":row.revision,"createdNodeIds":added,"updatedNodeIds":updated,"deletedNodeIds":deleted,
        "changedNodeIds":ids,"createdEdgeIds":edges,"deletedEdgeIds":removed,"updatedEdgeIds":edited_edges,
        "timelineUpdated":old["timeline"]!=after["timeline"],"documentUpdated":meta(old)!=meta(&after),
        "modifiedNodes":refs,"summary":summary,"undone":false,"createdAt":now,"updatedAt":now});
    sqlx::query("INSERT INTO operation_canvas_writes(user_id,canvas_id,op_id,actor,client_id,turn_id,before_json,after_json,public_json,created_at)
            VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(&op.user).bind(&row.id).bind(&op.id).bind(&op.actor).bind(&op.client).bind(&op.turn)
        .bind(before.as_ref().map(Value::to_string)).bind(after.to_string()).bind(public.to_string()).bind(now)
        .execute(db).await?;
    Ok(())
}

pub async fn writes(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    client: &str,
) -> Result<Vec<Value>, DbError> {
    sqlx::query_scalar::<_, String>(
        "SELECT public_json FROM operation_canvas_writes
        WHERE user_id=?1 AND (?2='' OR canvas_id=?2) AND actor='external'
        AND (?3='' OR client_id=?3) ORDER BY rowid DESC LIMIT 50",
    )
    .bind(user)
    .bind(canvas)
    .bind(client)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|item| parse(item))
    .collect()
}

fn reverse(current: &mut Value, before: &Value, after: &Value) -> Result<(), DbError> {
    // Compare complete changed nodes, preserving independent subsequent edits.
    if after["createdAt"] != current["createdAt"] {
        return Err(changed());
    }
    if meta(before) != meta(after) || before["timeline"] != after["timeline"] {
        let mut check = after.clone();
        for key in ["revision", "updatedAt", "viewport"] {
            check[key] = current[key].clone()
        }
        let mut now = current.clone();
        for key in ["revision", "updatedAt", "viewport"] {
            now[key] = current[key].clone()
        }
        if check != now {
            return Err(changed());
        }
        *current = before.clone();
        return Ok(());
    }
    let mut removed = BTreeSet::new();
    for key in ["nodes", "connections"] {
        let old = items(before, key);
        let new = items(after, key);
        let live = items(current, key);
        let [created, updated, deleted] = diff(before, after, key);
        let touched: BTreeSet<&str> = created
            .iter()
            .chain(&updated)
            .chain(&deleted)
            .map(String::as_str)
            .collect();
        if touched.iter().any(|id| new.get(id) != live.get(id)) {
            return Err(changed());
        }
        if key == "nodes" {
            removed.extend(created.iter().cloned());
        }
        let mut result = Vec::new();
        for item in current[key].as_array().ok_or_else(changed)? {
            let id = item["id"].as_str().unwrap_or_default();
            if touched.contains(id) {
                if let Some(previous) = old.get(id) {
                    result.push((*previous).clone())
                }
            } else {
                result.push(item.clone())
            }
        }
        for (i, item) in before[key]
            .as_array()
            .ok_or_else(changed)?
            .iter()
            .enumerate()
        {
            if deleted.iter().any(|id| item["id"] == *id) {
                result.insert(i.min(result.len()), item.clone())
            }
        }
        current[key] = Value::Array(result);
    }
    for edge in current["connections"].as_array().into_iter().flatten() {
        if ["from", "to", "source", "target", "fromNodeId", "toNodeId"]
            .iter()
            .any(|key| edge[*key].as_str().is_some_and(|id| removed.contains(id)))
        {
            return Err(changed());
        }
    }
    for id in &removed {
        if current["timeline"]["clips"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|clip| clip["nodeId"] == *id)
            || current["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|n| n["parentId"] == *id || n["metadata"]["generatedFromNodeId"] == *id)
        {
            return Err(changed());
        }
    }
    Ok(())
}

pub async fn undo(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    write_id: &str,
    turn: &str,
    client: &str,
    receipt: Option<&Operation>,
) -> Result<(Value, Option<CanvasProjectRow>), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(op) = receipt
        && let Some(prior) = lookup(&mut tx, op).await?
    {
        return Ok((prior, None));
    }
    let latest;
    let write_id = if turn.is_empty() && write_id == "latest" {
        if canvas.is_empty() {
            return Err(DbError::Invalid("撤销最近写入需指定画布".into()));
        }
        latest = sqlx::query_scalar::<_, String>(
            "SELECT op_id FROM operation_canvas_writes WHERE user_id=?1 AND canvas_id=?2
             AND actor='external' AND undone=0 AND (?3='' OR client_id=?3) ORDER BY rowid DESC LIMIT 1",
        )
        .bind(user)
        .bind(canvas)
        .bind(client)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DbError::NotFound("当前画布无可撤销的外部写入".into()))?;
        latest.as_str()
    } else {
        write_id
    };
    let records = sqlx::query(
        "SELECT canvas_id,op_id,actor,client_id,before_json,after_json,public_json,undone
       FROM operation_canvas_writes WHERE user_id=?1 AND (?2='' OR canvas_id=?2) AND (
        (?3<>'' AND turn_id=?3 AND actor='assistant') OR
        (?3='' AND op_id=?4 AND actor='external')) ORDER BY rowid DESC",
    )
    .bind(user)
    .bind(canvas)
    .bind(turn)
    .bind(write_id)
    .fetch_all(&mut *tx)
    .await?;
    let first = records
        .first()
        .ok_or_else(|| DbError::NotFound("未找到可撤销的画布操作".into()))?;
    let id = first.try_get::<String, _>("canvas_id")?;
    if !turn.is_empty() {
        let prior: Option<String> = sqlx::query_scalar(
            "SELECT json_extract(output_json,'$.undoReceipt') FROM rs_assistant_turns
            WHERE id=? AND user_id=? AND canvas_id=? AND json_extract(output_json,'$.undone')=1",
        )
        .bind(turn)
        .bind(user)
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(data) = prior {
            return Ok((parse(&data)?, None));
        }
    }
    if !client.is_empty() && first.try_get::<&str, _>("client_id")? != client {
        return Err(DbError::Forbidden("外部客户端只能撤销自己的写入".into()));
    }
    if first.try_get::<bool, _>("undone")? {
        return Err(DbError::Conflict("本次操作已经撤销".into()));
    }
    let row = repo_canvas::read_in(&mut tx, user, &id)
        .await?
        .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    let mut current = document(&row)?;
    let mut restored = BTreeSet::new();
    let mut public = Vec::new();
    let mut ids = Vec::new();
    let mut remove_canvas = false;
    for r in records {
        if r.try_get::<&str, _>("canvas_id")? != id || r.try_get::<bool, _>("undone")? {
            return Err(changed());
        }
        let item = parse(r.try_get("public_json")?)?;
        ids.push(r.try_get::<String, _>("op_id")?);
        for target in item["changedNodeIds"].as_array().into_iter().flatten() {
            if let Some(n) = target.as_str() {
                restored.insert(n.to_owned());
            }
        }
        let after = parse(r.try_get("after_json")?)?;
        if let Some(before) = r.try_get::<Option<&str>, _>("before_json")? {
            reverse(&mut current, &parse(before)?, &after)?;
        } else {
            if current!=after || sqlx::query_scalar::<_,bool>("SELECT EXISTS(
               SELECT 1 FROM canvas_unit_links WHERE canvas_id=?1
               UNION ALL SELECT 1 FROM canvas_drawings WHERE canvas_id=?1 AND user_id=?2 AND deleted_at IS NULL
               UNION ALL SELECT 1 FROM task_bindings WHERE user_id=?2 AND canvas_project_id=?1
               UNION ALL SELECT 1 FROM tasks WHERE user_id=?2 AND (project_id=?1 OR
                   (json_valid(input_json) AND json_extract(input_json,'$.metadata.canvasId')=?1)))")
                .bind(&id).bind(user).fetch_one(&mut *tx).await?{return Err(changed())}
            remove_canvas = true;
        }
        public.push(item);
    }
    if !restored.is_empty() && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT 1 FROM task_bindings b JOIN tasks t ON b.user_id=t.user_id AND b.task_id=t.id
           WHERE b.user_id=? AND b.canvas_project_id=? AND b.node_id IN(SELECT value FROM json_each(?))
           AND t.status IN ('queued','running','held'))").bind(user).bind(&id).bind(json!(restored).to_string())
           .fetch_one(&mut *tx).await?{return Err(changed())}
    let saved = if remove_canvas {
        if !crate::repo::delete_canvas_in(&mut tx, user, &id, Some(row.revision)).await? {
            return Err(changed());
        }
        None
    } else {
        repo_canvas::save_in(
            &mut tx,
            user,
            &id,
            current["title"].as_str().map(str::to_owned),
            Some(current.to_string()),
            Some(row.revision),
            "before_restore",
        )
        .await?
    };
    let revision = saved.as_ref().map_or(0, |v| v.revision);
    for item in &mut public {
        item["undone"] = json!(true);
        item["undoneRevision"] = json!(revision);
        item["updatedAt"] = json!(Utc::now().to_rfc3339());
        sqlx::query(
            "UPDATE operation_canvas_writes SET public_json=?,undone=1 WHERE user_id=? AND op_id=?",
        )
        .bind(item.to_string())
        .bind(user)
        .bind(item["opId"].as_str())
        .execute(&mut *tx)
        .await?;
    }
    let mut out = json!({"canvasId":id,"opId":write_id,"turnId":turn,"opIds":ids,"revision":revision,
        "clientId":public[0]["clientId"],"clientLabel":public[0]["clientLabel"],"restoredNodeIds":restored,
        "undone":true,"write":public[0]});
    if let Some(op) = receipt {
        record(&mut tx, op, Some(&out)).await?;
        out = op.response(out, false)
    }
    if !turn.is_empty() {
        crate::repo_turns::orders::mark_undo(&mut tx, user, turn, &id, &out).await?;
    }
    tx.commit().await?;
    Ok((out, saved))
}
