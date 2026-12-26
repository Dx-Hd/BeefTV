//! 提交单只保存无密钥请求及受管渠道版本。执行前复核上下文，并与任务在同一事务内关联。
use super::*;
use runs::{Guard, Run};
use sqlx::types::Json;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepare {
    #[serde(flatten)]
    guard: Guard,
    item_key: String,
    #[serde(default)]
    proposal_version: i64,
    request: Request,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approve {
    #[serde(flatten)]
    guard: Guard,
    submission_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Execute {
    #[serde(flatten)]
    guard: Guard,
    submission_id: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    #[serde(default)]
    project_id: String,
    #[serde(rename = "type")]
    pub task_type: String,
    #[serde(default)]
    operation: String,
    prompt: String,
    #[serde(default)]
    provider: String,
    pub model: String,
    #[serde(default)]
    pub logical_model_id: String,
    pub input: Value,
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    run_id: String,
    item_key: String,
    proposal_version: i64,
    proposal_hash: String,
    request_hash: String,
    #[serde(skip)]
    request_json: String,
    #[serde(skip)]
    config_signature: String,
    execution: Json<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    created_at: String,
    updated_at: String,
}
const SELECT:&str="SELECT id,run_id,item_key,COALESCE(proposal_version,0) proposal_version,COALESCE(proposal_hash,'') proposal_hash,
    request_hash,request_json,config_signature,execution_json execution,CAST(approved_at AS TEXT) approved_at,
    CAST(revoked_at AS TEXT) revoked_at,task_id,CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at
    FROM creation_submissions WHERE user_id=? AND run_id=?";

pub(super) async fn list_in(db: &mut SqliteConnection, user: &str, id: &str) -> Result<Value> {
    let rows = sqlx::query_as::<_, Item>(&format!("{SELECT} ORDER BY created_at,id"))
        .bind(user)
        .bind(id)
        .fetch_all(db)
        .await?;
    Ok(json!(rows))
}
async fn item(db: &mut SqliteConnection, run: &Run, id: &str) -> Result<Item> {
    sqlx::query_as(&format!("{SELECT} AND id=?"))
        .bind(&run.user_id)
        .bind(&run.id)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(missing)
}
pub(super) fn node_id(input: &Value) -> &str {
    let id = string(input, "nodeId");
    if id.is_empty() {
        string(&input["metadata"], "nodeId")
    } else {
        id
    }
}
fn spec(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else {
        v.as_str()
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| v.to_string())
    }
}
fn array<'a>(object: &'a Value, key: &str) -> Result<&'a [Value]> {
    match &object[key] {
        Value::Null => Ok(&[]),
        Value::Array(values) => Ok(values),
        _ => Err(invalid("任务参考素材列表无效")),
    }
}
fn verify_media(run: &Run, version: i64, req: &Request) -> Result<()> {
    if run.canvas_id.is_empty()
        || req.project_id != run.canvas_id
        || version != run.approved_proposal_version
    {
        return Err(conflict("请先确认画布与当前方案版本"));
    }
    let id = node_id(&req.input);
    let ops = run.ops()?;
    let op = ops
        .iter()
        .find(|v| {
            !id.is_empty()
                && v["id"] == id
                && matches!(string(v, "type"), "add_node" | "update_node")
        })
        .ok_or_else(|| conflict("任务节点未获批准"))?;
    if op["type"] == "add_node" && op["nodeType"] != req.input["mode"] {
        return Err(conflict("任务类型不符合方案"));
    }
    let meta = canvas_ops::metadata(op);
    let mut prompt = string(&meta, "prompt");
    if prompt.is_empty() {
        prompt = string(&meta, "text")
    }
    if prompt.is_empty() || prompt != req.prompt.trim() || string(&meta, "model") != req.model {
        return Err(conflict("生成提示词或模型与获批方案不同"));
    }
    for (field, spec_key) in [
        ("size", "size"),
        ("seconds", "videoSeconds"),
        ("vquality", "vquality"),
        ("quality", "quality"),
    ] {
        let approved = spec(&meta[field]);
        let actual = spec(&req.input["config"][spec_key]);
        if field == "quality"
            && [&approved, &actual]
                .iter()
                .all(|v| matches!(v.to_ascii_lowercase().as_str(), "" | "auto" | "any"))
        {
            continue;
        }
        if !approved.is_empty() && !approved.eq_ignore_ascii_case(&actual) {
            return Err(conflict("生成规格与获批方案不同"));
        }
    }
    let refs = array(&meta, "referenceNodeIds")?;
    let images = array(&req.input, "referenceImages")?;
    if refs.len() != images.len() || refs.iter().zip(images).any(|(id, v)| id != &v["id"]) {
        return Err(conflict("图片引用与获批方案不同"));
    }
    if !array(&req.input, "referenceVideos")?.is_empty()
        || !array(&req.input, "referenceAudios")?.is_empty()
    {
        return Err(conflict("当前方案没有授权视频或音频参考输入"));
    }
    Ok(())
}
async fn validate(
    db: &mut SqliteConnection,
    run: &Run,
    version: i64,
    req: &mut Request,
) -> Result<()> {
    run.available()?;
    let mode = match req.task_type.as_str() {
        "text" | "canvas_text" => "text",
        "canvas_image" => "image",
        "canvas_video" => "video",
        _ => return Err(invalid("不支持的创作任务类型")),
    };
    if req.input["mode"] != mode
        || string(&req.input, "prompt") != req.prompt.trim()
        || req.model.trim().is_empty()
        || !req.input["mask"].is_null()
        || !matches!(spec(&req.input["config"]["count"]).as_str(), "" | "1")
        || matches!(
            req.operation.as_str(),
            "cloud_agent" | "cloud_agent_step" | "agent_memory_compact"
        )
        || TaskRow::manual_replay(&req.input.to_string())
        || !req.input["cloudAgent"].is_null()
    {
        return Err(invalid("创作请求的模式、数量、模型或提示词无效"));
    }
    if version < 0 || version > 0 && (!run.approved() || version != run.approved_proposal_version) {
        return Err(conflict("方案已经更改"));
    }
    if mode == "text" {
        if !req.project_id.is_empty() && req.project_id != run.canvas_id {
            return Err(conflict("策划任务画布不匹配"));
        }
    } else {
        if !req.input["agentRequests"].is_null() {
            return Err(invalid("媒体任务不能携带其他协议请求"));
        }
        verify_media(run, version, req)?;
    }
    let canvas = if req.project_id.is_empty() {
        json!({})
    } else {
        canvas_ops::read(db, run).await?.1
    };
    let nodes = canvas_ops::objects(&canvas, "nodes")?;
    for (field, kind) in [
        ("referenceImages", "image"),
        ("referenceVideos", "video"),
        ("referenceAudios", "audio"),
    ] {
        if req.input[field].is_null() {
            continue;
        }
        let refs = req.input[field]
            .as_array_mut()
            .ok_or_else(|| invalid("参考素材格式无效"))?;
        for media in refs {
            let key = string(media, "storageKey");
            if mode != "text" {
                let node = nodes
                    .get(string(media, "id"))
                    .ok_or_else(|| conflict("参考节点不存在"))?;
                if node["type"] != "image"
                    || node["metadata"]["status"] != "success"
                    || node["metadata"]["storageKey"] != key
                {
                    return Err(conflict("素材已变化或尚未就绪"));
                }
            }
            let rid = key
                .strip_prefix("resource:")
                .ok_or_else(|| invalid("请先将参考素材存入资源库"))?;
            let r = canvas_ops::resource(db, &run.user_id, rid).await?;
            if r.kind != kind {
                return Err(invalid("参考资源与任务输入类型不符"));
            }
            if let Some(obj) = media.as_object_mut() {
                obj.remove("url");
                obj.remove("dataUrl");
            }
            media["bytes"] = json!(r.size);
            media["durationMs"] = json!(r.duration_ms);
        }
    }
    validate_json(&json!(req))?;
    Ok(())
}

pub type Resolve<'a> =
    dyn Fn(&mut Request) -> std::result::Result<String, DbError> + Send + Sync + 'a;
fn quote(req: &Request, signature: &str) -> Value {
    let mut options = json!({});
    for k in ["size", "videoSeconds", "vquality", "quality", "maxTokens"] {
        if let Some(v) = req.input["config"].get(k) {
            options[k] = v.clone()
        }
    }
    json!({"configHash":hash(&json!([signature,options])),"model":req.model,"options":options})
}
pub async fn prepare(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    mut req: Prepare,
    resolve: &Resolve<'_>,
) -> Result<Value> {
    if req.item_key.trim().is_empty() || req.item_key.len() > 160 {
        return Err(invalid("缺少稳定执行项键"));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let run = runs::load(&mut tx, user, id).await?;
    run.guard(&req.guard)?;
    let signature = resolve(&mut req.request)?;
    validate(&mut tx, &run, req.proposal_version, &mut req.request).await?;
    let body = json_text(&json!(req.request));
    let fingerprint = digest(&body);
    let prior = sqlx::query_as::<_, Item>(&format!("{SELECT} AND item_key=?"))
        .bind(user)
        .bind(id)
        .bind(&req.item_key)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(existing) = prior {
        if existing.request_hash != fingerprint || existing.proposal_version != req.proposal_version
        {
            return Err(conflict("同一执行项的输入发生变化"));
        }
        return Ok(json!(existing));
    }
    let sid = uid();
    let now = Utc::now().to_rfc3339();
    let execution = quote(&req.request, &signature);
    sqlx::query("INSERT INTO creation_submissions(id,user_id,run_id,item_key,proposal_version,proposal_hash,request_json,request_hash,
        execution_json,config_signature,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11)")
        .bind(&sid).bind(user).bind(id).bind(req.item_key).bind(req.proposal_version).bind(&run.approved_proposal_hash)
        .bind(body).bind(fingerprint).bind(execution.to_string()).bind(signature).bind(now).execute(&mut *tx).await?;
    let saved = item(&mut tx, &run, &sid).await?;
    tx.commit().await?;
    Ok(json!(saved))
}
async fn refresh(
    db: &mut SqliteConnection,
    run: &Run,
    row: &Item,
    resolve: &Resolve<'_>,
) -> Result<Request> {
    if row.revoked_at.is_some()
        || row.proposal_version > 0 && row.proposal_hash != run.approved_proposal_hash
    {
        return Err(conflict("执行项已撤销或所属方案已更改"));
    }
    let mut req: Request = serde_json::from_str(&row.request_json)
        .map_err(|_| conflict("执行项请求无效，请重新确认"))?;
    let signature = resolve(&mut req)?;
    validate(db, run, row.proposal_version, &mut req).await?;
    if signature != row.config_signature
        || quote(&req, &signature) != row.execution.0
        || hash(&json!(req)) != row.request_hash
    {
        return Err(conflict("执行配置或引用素材已变化，请重新准备并确认"));
    }
    Ok(req)
}
pub async fn approve(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    req: Approve,
    resolve: &Resolve<'_>,
) -> Result<Value> {
    let ids = req.submission_ids;
    if !(1..=20).contains(&ids.len()) || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(invalid("请选择 1 到 20 个不同执行项"));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let run = runs::load(&mut tx, user, id).await?;
    run.guard(&req.guard)?;
    let mut result = vec![];
    let now = Utc::now().to_rfc3339();
    for sid in ids {
        let mut row = item(&mut tx, &run, &sid).await?;
        refresh(&mut tx, &run, &row, resolve).await?;
        if row.approved_at.is_none() {
            sqlx::query("UPDATE creation_submissions SET approved_at=?1,updated_at=?1 WHERE id=?2 AND user_id=?3 AND run_id=?4 AND revoked_at IS NULL")
                .bind(&now).bind(&sid).bind(user).bind(id).execute(&mut *tx).await?;
            row.approved_at = Some(now.clone());
            row.updated_at = now.clone();
        }
        result.push(row);
    }
    run.guard(&req.guard)?;
    tx.commit().await?;
    Ok(json!({"submissions":result}))
}
pub async fn execute(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    req: Execute,
    resolve: &Resolve<'_>,
) -> Result<TaskRow> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let run = runs::load(&mut tx, user, id).await?;
    run.guard(&req.guard)?;
    let row = item(&mut tx, &run, &req.submission_id).await?;
    if let Some(task_id) = row.task_id {
        let prior = sqlx::query_as::<_, TaskRow>(&format!(
            "{} WHERE user_id=? AND id=? AND creation_submission_id=?",
            repo::TASK_SELECT
        ))
        .bind(user)
        .bind(task_id)
        .bind(&row.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(missing)?;
        return Ok(prior.with_outcome());
    }
    if row.approved_at.is_none() {
        return Err(conflict("此任务尚未确认"));
    }
    let mut prepared = refresh(&mut tx, &run, &row, resolve).await?;
    let op = format!("creation:{}", row.id);
    if !prepared.input["metadata"].is_null() && !prepared.input["metadata"].is_object() {
        return Err(invalid("任务元数据无效"));
    }
    prepared.input["metadata"]["clientOperationId"] = json!(op);
    prepared.input["metadata"]["creationRunId"] = json!(id);
    let admission = repo::CreateTaskInput {
        project_id: prepared.project_id,
        client_operation_id: Some(op),
        task_type: prepared.task_type,
        operation: prepared.operation,
        provider: prepared.provider,
        model: prepared.model,
        prompt: prepared.prompt,
        input_json: prepared.input.to_string(),
    };
    run.guard(&req.guard)?;
    let task = repo::enqueue_in(&mut tx, user, admission, &row.request_hash, vec![]).await?;
    sqlx::query("UPDATE tasks SET creation_submission_id=? WHERE id=? AND user_id=?")
        .bind(&row.id)
        .bind(&task.id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let saved=sqlx::query("UPDATE creation_submissions SET task_id=?,updated_at=? WHERE id=? AND user_id=? AND run_id=?
        AND task_id IS NULL AND revoked_at IS NULL AND approved_at IS NOT NULL")
        .bind(&task.id).bind(Utc::now().to_rfc3339()).bind(&row.id).bind(user).bind(id).execute(&mut *tx).await?;
    if saved.rows_affected() != 1 {
        return Err(conflict("执行项状态已变化"));
    }
    tx.commit().await?;
    Ok(task)
}
