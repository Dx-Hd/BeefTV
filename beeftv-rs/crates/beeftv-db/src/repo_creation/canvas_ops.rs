//! 将批准时的字段与提交时的最新文档比较，防止提案覆盖用户后续操作。
use super::*;
use crate::{
    models::{CanvasProjectRow, ResourceRow},
    repo_canvas,
};
use runs::{Guard, Run};
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    #[serde(flatten)]
    guard: Guard,
    expected_snapshot_hash: String,
    document: Value,
}

pub(super) async fn resource(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
) -> Result<ResourceRow> {
    sqlx::query_as(&format!(
        "{} WHERE id=? AND user_id=? AND status='ready'",
        crate::repo_resources::RESOURCE_SELECT
    ))
    .bind(id)
    .bind(user)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| DbError::NotFound("当前工作区没有该可用素材".into()))
}
pub(super) async fn read(
    db: &mut SqliteConnection,
    run: &Run,
) -> Result<(CanvasProjectRow, Value)> {
    let row = repo_canvas::read_in(db, &run.user_id, &run.canvas_id)
        .await?
        .ok_or_else(missing)?;
    let doc = serde_json::from_str::<Value>(&row.payload_json)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| conflict("画布内容无效"))?;
    Ok((row, doc))
}
pub(super) async fn create(db: &mut SqliteConnection, user: &str, stamp: &str) -> Result<String> {
    let id = uid();
    let data = json!({"id":id,"title":"智能创作","createdAt":stamp,"updatedAt":stamp,
        "nodes":[],"connections":[],"chatSessions":[],"activeChatId":null,"backgroundMode":"dots",
        "showImageInfo":true,"viewport":{"x":0,"y":0,"k":1},"directorScenes":[]});
    let row = CanvasProjectRow {
        id: id.clone(),
        user_id: user.into(),
        title: "智能创作".into(),
        project_id: String::new(),
        library_folder_id: String::new(),
        payload_json: data.to_string(),
        revision: 1,
        created_at: stamp.into(),
        updated_at: stamp.into(),
    };
    repo_canvas::create_in(db, row).await?;
    Ok(id)
}
pub async fn snapshot(pool: &SqlitePool, user: &str, id: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let run = runs::load(&mut tx, user, id).await?;
    let (_, doc) = read(&mut tx, &run).await?;
    tx.commit().await?;
    Ok(json!({"document":doc,"snapshotHash":hash(&doc)}))
}
pub(super) fn objects<'a>(doc: &'a Value, field: &str) -> Result<BTreeMap<&'a str, &'a Value>> {
    let mut map = BTreeMap::new();
    if doc[field].is_null() {
        return Ok(map);
    }
    for item in doc[field]
        .as_array()
        .ok_or_else(|| invalid("画布节点或连线格式无效"))?
    {
        let id = string(item, "id");
        if id.is_empty() || map.insert(id, item).is_some() {
            return Err(invalid("画布标识为空或重复"));
        }
    }
    Ok(map)
}

fn merged(mut base: Value, patch: &Value) -> Value {
    if !base.is_object() {
        base = json!({})
    }
    if let Some(fields) = patch.as_object() {
        for (k, v) in fields {
            base[k] = v.clone()
        }
    }
    base
}
pub(super) fn metadata(op: &Value) -> Value {
    merged(op["patch"]["metadata"].clone(), &op["metadata"])
}
fn supplied(object: &Value, key: &str, default: Value) -> Value {
    object
        .get(key)
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(default)
}
fn added(op: &Value) -> Result<Value> {
    let kind = string(op, "nodeType");
    let (title, w, h) = match kind {
        "text" => ("文本", 340, 240),
        "markdown" => ("Markdown", 420, 320),
        "image" => ("图片", 720, 405),
        "video" => ("视频", 720, 405),
        "audio" => ("音频", 340, 120),
        "upscale" => ("AI超分", 420, 240),
        "frame" => ("背板", 760, 520),
        "batch-table" => ("批量创作表", 1280, 560),
        "script" => ("分镜脚本", 920, 360),
        _ => return Err(invalid("不支持该节点类型")),
    };
    let mut meta = json!({"content":"","status":"idle"});
    if op["metadata"].is_null() {
        match kind {
            "text" => meta["fontSize"] = json!(14),
            "image" | "video" | "audio" => {
                meta["prompt"] = json!("");
                meta["composerContent"] = json!("");
            }
            "frame" => {
                meta = json!({"frame":{"collapsed":false,"expandedWidth":760,"expandedHeight":520}})
            }
            "batch-table" => {
                meta = json!({"status":"idle","batchTable":{"operation":"try_on","concurrency":10,
                "referenceColumns":(1..=3).map(|i|json!({"id":format!("reference-{i}"),"label":format!("参考图 {i}")})).collect::<Vec<_>>(),"rows":[]}})
            }
            "script" => {
                meta = json!({"status":"idle","workflowKind":"script","storyboard":{"rows":[],
                "visibleColumns":["shotNumber","durationSeconds","videoMotionPrompt","dialogue","assets"],"referenceNodeIds":[]}})
            }
            _ => {}
        }
    }
    let position = supplied(
        op,
        "position",
        json!({"x":supplied(op,"x",json!(0)),"y":supplied(op,"y",json!(0))}),
    );
    if !position["x"].is_number()
        || !position["y"].is_number()
        || ["width", "height"]
            .iter()
            .any(|k| !op[*k].is_null() && op[*k].as_f64().is_none_or(|v| v <= 0.0))
    {
        return Err(invalid("节点位置或尺寸无效"));
    }
    let title = if string(op, "title").is_empty() {
        title
    } else {
        string(op, "title")
    };
    Ok(
        json!({"id":op["id"],"type":kind,"title":title,"position":position,"width":supplied(op,"width",json!(w)),
        "height":supplied(op,"height",json!(h)),"metadata":merged(meta,&op["metadata"])}),
    )
}

pub(super) async fn baseline(
    db: &mut SqliteConnection,
    run: &Run,
    ops: &[Value],
) -> Result<String> {
    if !(1..=100).contains(&ops.len()) {
        return Err(invalid("方案须包含 1 到 100 项画布操作"));
    }
    validate_json(&json!(ops))?;
    let original = if run.canvas_id.is_empty() {
        json!({})
    } else {
        read(db, run).await?.1
    };
    let nodes = objects(&original, "nodes")?;
    let mut new_ids = HashSet::new();
    let mut before = BTreeMap::new();
    for op in ops {
        let id = string(op, "id");
        let kind = string(op, "type");
        if kind == "select_nodes" {
            continue;
        }
        if id.is_empty() || id.len() > 160 {
            return Err(invalid("画布操作需要稳定 ID"));
        }
        for meta in [&op["metadata"], &op["patch"]["metadata"]] {
            if !meta.is_null() && !meta.is_object() {
                return Err(invalid("节点数据格式无效"));
            }
            if let Some(key) = meta["storageKey"].as_str().filter(|v| !v.is_empty()) {
                let rid = key
                    .strip_prefix("resource:")
                    .ok_or_else(|| invalid("请先将素材存入当前工作区"))?;
                resource(db, &run.user_id, rid).await?;
            }
        }
        match kind {
            "add_node" => {
                if !new_ids.insert(id) || nodes.contains_key(id) {
                    return Err(conflict("新增节点标识重复"));
                }
                added(op)?;
            }
            "update_node" => {
                let old = nodes.get(id).ok_or_else(|| conflict("待修改节点不存在"))?;
                let snapshot = before
                    .entry(id)
                    .or_insert_with(|| json!({"id":id,"metadata":{}}));
                if let Some(patch) = op.get("patch") {
                    for k in patch
                        .as_object()
                        .ok_or_else(|| invalid("节点补丁格式无效"))?
                        .keys()
                    {
                        if !matches!(
                            k.as_str(),
                            "title" | "position" | "width" | "height" | "metadata"
                        ) {
                            return Err(invalid("方案包含不支持的节点字段"));
                        }
                        if k != "metadata" {
                            snapshot[k] = old[k].clone();
                        }
                    }
                }
                for k in metadata(op)
                    .as_object()
                    .into_iter()
                    .flat_map(|obj| obj.keys())
                {
                    snapshot["metadata"][k] = old["metadata"][k].clone();
                }
            }
            "connect_nodes" => {
                if !new_ids.insert(id)
                    || string(op, "fromNodeId").is_empty()
                    || string(op, "toNodeId").is_empty()
                {
                    return Err(invalid("连线需唯一标识及两个端点"));
                }
            }
            _ => return Err(invalid("创作方案只允许新增、连线、更新和选择节点")),
        }
    }
    let selected = json!({"nodes":before.into_values().collect::<Vec<_>>()});
    validate_json(&selected)?;
    Ok(selected.to_string())
}

fn guard_edit(current: &Value, saved: &Value, changes: &Value) -> Result<()> {
    if let Some(changes) = changes.as_object() {
        for (k, v) in changes {
            if k != "metadata" && current[k] != saved[k] && current[k] != *v {
                return Err(conflict("节点已被手工编辑，请重新确认"));
            }
        }
    }
    Ok(())
}

async fn verify_result(
    db: &mut SqliteConnection,
    run: &Run,
    node: &str,
    before: &Value,
    after: &Value,
) -> Result<()> {
    let task = string(after, "taskId");
    let task = if task.is_empty() {
        string(after, "generationTaskId")
    } else {
        task
    };
    let (request,result):(String,String)=sqlx::query_as("SELECT s.request_json,t.result_json FROM creation_submissions s
        JOIN tasks t ON t.id=s.task_id AND t.user_id=s.user_id AND t.creation_submission_id=s.id
        WHERE s.user_id=? AND s.run_id=? AND t.id=? AND t.status='succeeded' AND s.approved_at IS NOT NULL
         AND s.revoked_at IS NULL AND s.proposal_hash=?")
        .bind(&run.user_id).bind(&run.id).bind(task).bind(&run.approved_proposal_hash)
        .fetch_optional(&mut *db).await?.ok_or_else(||conflict("结果必须来自本方案已成功的任务"))?;
    let req: Value = serde_json::from_str(&request).map_err(|_| invalid("任务记录无效"))?;
    if submissions::node_id(&req["input"]) != node {
        return Err(conflict("任务不属于当前创作节点"));
    }
    let key = string(after, "storageKey");
    let rid = key
        .strip_prefix("resource:")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| conflict("请使用任务交付的资源"))?;
    let result: Value = serde_json::from_str(&result).map_err(|_| invalid("任务产物无效"))?;
    let contains = |v: &Value| {
        v["storageKey"] == key
            || v["resourceId"] == rid
            || v["url"] == format!("/api/resources/{rid}/file")
    };
    if !["images", "outputs", "videos", "audios"]
        .iter()
        .filter_map(|k| result[*k].as_array())
        .flatten()
        .chain([&result["video"], &result["audio"], &result["image"]])
        .any(|v| contains(v) || ["image", "audio", "video"].iter().any(|k| contains(&v[*k])))
    {
        return Err(conflict("回写的资源不属于任务产物"));
    }
    let res = resource(db, &run.user_id, rid).await?;
    let fields = json!({"content":format!("/api/resources/{rid}/file"),"storageKey":key,"taskId":task,"generationTaskId":task,
        "status":"success","naturalWidth":res.width,"naturalHeight":res.height,"durationMs":res.duration_ms,"bytes":res.size,"mimeType":res.mime_type});
    if before
        .as_object()
        .is_some_and(|o| o.keys().any(|k| after.get(k).is_none()))
    {
        return Err(conflict("结果不能移除已有字段"));
    }
    for (k, value) in after.as_object().ok_or_else(|| invalid("节点元数据无效"))? {
        if before.get(k) == Some(value) || fields.get(k) == Some(value) {
            continue;
        }
        if k == "assetId" {
            let linked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE user_id=? AND id=? AND json_valid(payload_json)
              AND EXISTS(SELECT 1 FROM json_tree(assets.payload_json) WHERE value=? OR value=?))")
              .bind(&run.user_id).bind(string(after,"assetId")).bind(key).bind(format!("/api/resources/{rid}/file")).fetch_one(&mut *db).await?;
            if linked {
                continue;
            }
        }
        return Err(conflict("结果回写超出任务产物范围"));
    }
    Ok(())
}

async fn validate_diff(
    db: &mut SqliteConnection,
    run: &Run,
    old: &Value,
    new: &Value,
) -> Result<()> {
    let ops = run.ops()?;
    let baseline: Value = if run.baseline.is_empty() {
        json!({})
    } else {
        serde_json::from_str(&run.baseline).map_err(|_| conflict("方案基准记录无效"))?
    };
    let frozen = objects(&baseline, "nodes")?;
    let old_nodes = objects(old, "nodes")?;
    let new_nodes = objects(new, "nodes")?;
    let old_edges = objects(old, "connections")?;
    let new_edges = objects(new, "connections")?;
    for source in [old, new] {
        for k in source
            .as_object()
            .ok_or_else(|| invalid("画布文档无效"))?
            .keys()
        {
            if !matches!(k.as_str(), "nodes" | "connections" | "updatedAt")
                && new.get(k) != old.get(k)
            {
                return Err(conflict("画布修改超出方案范围"));
            }
        }
    }
    for (&id, &before) in &old_nodes {
        let next = *new_nodes
            .get(id)
            .ok_or_else(|| conflict("未批准删除旧节点"))?;
        if next == before {
            continue;
        }
        let mut expected = before.clone();
        let mut approved = false;
        for op in ops.iter().filter(|op| op["id"] == id) {
            if op["type"] == "add_node" {
                approved = true;
                continue;
            }
            if op["type"] != "update_node" {
                continue;
            }
            approved = true;
            let meta = metadata(op);
            let checkpoint = frozen
                .get(id)
                .ok_or_else(|| conflict("需要重新确认修改节点"))?;
            guard_edit(before, checkpoint, &op["patch"])?;
            guard_edit(&before["metadata"], &checkpoint["metadata"], &meta)?;
            let next_meta = merged(expected["metadata"].clone(), &meta);
            expected = merged(expected, &op["patch"]);
            expected["metadata"] = next_meta;
        }
        if !approved {
            return Err(conflict("节点不在本次方案中"));
        }
        if &expected == next {
            continue;
        }
        let approved_metadata = expected["metadata"].take();
        expected["metadata"] = next["metadata"].clone();
        if &expected != next {
            return Err(conflict("节点字段超出获批范围"));
        }
        verify_result(db, run, id, &approved_metadata, &next["metadata"]).await?;
    }
    for (&id, &node) in &new_nodes {
        if old_nodes.contains_key(id) {
            continue;
        }
        let op = ops
            .iter()
            .find(|v| v["type"] == "add_node" && v["id"] == id)
            .ok_or_else(|| conflict("新增节点未获批准"))?;
        if added(op)? != *node {
            return Err(conflict("新增节点与批准方案不一致"));
        }
        if let Some(key) = node["metadata"]["storageKey"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            resource(
                db,
                &run.user_id,
                key.strip_prefix("resource:")
                    .ok_or_else(|| invalid("素材引用无效"))?,
            )
            .await?;
        }
    }
    if old_edges.iter().any(|(id, v)| new_edges.get(id) != Some(v)) {
        return Err(conflict("未批准删除或更改既有连线"));
    }
    for (id, edge) in new_edges {
        if old_edges.contains_key(id) {
            continue;
        }
        let op = ops
            .iter()
            .find(|op| op["type"] == "connect_nodes" && op["id"] == id)
            .ok_or_else(|| conflict("连线未获批准"))?;
        let mut expected = json!({"id":id,"fromNodeId":op["fromNodeId"],"toNodeId":op["toNodeId"]});
        for key in ["fromHandleId", "toHandleId"] {
            if !string(op, key).is_empty() {
                expected[key] = op[key].clone()
            }
        }
        if *edge != expected
            || !new_nodes.contains_key(string(edge, "fromNodeId"))
            || !new_nodes.contains_key(string(edge, "toNodeId"))
        {
            return Err(conflict("连线与批准方案不同"));
        }
    }
    Ok(())
}

pub async fn commit(pool: &SqlitePool, user: &str, id: &str, req: Commit) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let run = runs::load(&mut tx, user, id).await?;
    run.guard(&req.guard)?;
    if matches!(run.status.as_str(), "cancelled" | "paused") {
        return Err(conflict("请先恢复创作"));
    }
    let (row, original) = read(&mut tx, &run).await?;
    if req.expected_snapshot_hash != hash(&original) {
        return Err(conflict("画布已变化，请重新读取后核对"));
    }
    validate_json(&req.document)?;
    validate_diff(&mut tx, &run, &original, &req.document).await?;
    let saved = repo_canvas::save_in(
        &mut tx,
        user,
        &row.id,
        None,
        Some(req.document.to_string()),
        Some(row.revision),
        "automatic",
    )
    .await?
    .ok_or_else(missing)?;
    let doc: Value =
        serde_json::from_str(&saved.payload_json).map_err(|_| conflict("画布文档损坏"))?;
    tx.commit().await?;
    Ok(json!({"snapshotHash":hash(&doc)}))
}
