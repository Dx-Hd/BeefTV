//! 团队生成在一个写事务中核对额度、预留、建立回执、标记画布并入队。
pub mod status;
use super::{Entry, LedgerError, Result, change_balance, check_budget, settlement};
use crate::{
    DbError,
    models::{CanvasProjectRow, TaskRow},
    repo::{self, CreateTaskBindingInput, CreateTaskInput},
    repo_team_canvas,
};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

pub async fn ensure_schema(pool: &SqlitePool) -> std::result::Result<(), DbError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS rs_team_jobs (
        task_id TEXT PRIMARY KEY, team_id TEXT NOT NULL, member_id TEXT NOT NULL, operation_id TEXT NOT NULL,
        position INTEGER NOT NULL, scene TEXT NOT NULL, request_hash TEXT NOT NULL, hosted INTEGER NOT NULL,
        batch INTEGER NOT NULL, bind INTEGER NOT NULL, source_revision INTEGER NOT NULL,
        UNIQUE(team_id, operation_id, position)
    )").execute(pool).await?;
    Ok(())
}

#[derive(Clone)]
pub struct Order {
    pub node: String,
    pub copy_of: Option<String>,
    pub pricing: Value,
    pub setting: String,
    pub config_revision: i64,
    pub task: CreateTaskInput,
    pub bind: bool,
    pub held: bool,
}

pub struct Submission {
    pub canvas: CanvasProjectRow,
    pub member: String,
    pub operation: String,
    pub digest: String,
    pub scene: String,
    pub hosted: bool,
    pub batch: bool,
    pub items: Vec<Order>,
}

#[derive(FromRow, Debug)]
pub struct Record {
    pub task_id: String,
    pub member_id: String,
    pub scene: String,
    pub operation_id: String,
    pub request_hash: String,
    pub batch: bool,
    pub bind: bool,
    pub charge_json: String,
}

impl Record {
    pub fn charge(&self) -> Result<Value> {
        serde_json::from_str(&self.charge_json).map_err(|_| LedgerError::Review)
    }
}

const SELECT:&str="SELECT j.team_id,c.canvas_id,c.node_id,c.kind,j.task_id,j.member_id,j.scene,j.operation_id,j.request_hash,j.batch,j.bind,
    json_object('id',c.id,'teamId',c.team_id,'memberId',c.member_id,'taskId',c.task_id,'canvasId',c.canvas_id,
    'nodeId',c.node_id,'operationId',j.operation_id,'kind',c.kind,'modelKey',c.model_key,'points',c.points,
    'aspectRatio',c.aspect_ratio,'status',c.status,'rateRevision',c.rate_revision,'configRevision',c.config_revision,
    'canvasRevision',c.canvas_revision,'createdAt',c.created_at,'updatedAt',c.updated_at) charge_json
    FROM rs_team_jobs j JOIN dxtv_team_generation_charges c ON j.task_id=c.task_id AND j.team_id=c.team_id AND j.member_id=c.member_id
    WHERE j.team_id=?";

async fn operation_rows(
    db: &mut SqliteConnection,
    team: &str,
    operation: &str,
) -> Result<Vec<Record>> {
    Ok(sqlx::query_as::<_, Record>(&format!(
        "{SELECT} AND j.operation_id=? ORDER BY j.position"
    ))
    .bind(team)
    .bind(operation)
    .fetch_all(db)
    .await?)
}

pub async fn operation(pool: &SqlitePool, team: &str, id: &str) -> Result<Vec<Record>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    settlement::reconcile(&mut tx, team).await?;
    let rows = operation_rows(&mut tx, team, id).await?;
    tx.commit().await?;
    Ok(rows)
}

#[derive(FromRow, Debug)]
pub struct Snapshot {
    #[sqlx(flatten)]
    pub job: Record,
    #[sqlx(flatten)]
    pub task: TaskRow,
    pub canvas_revision: Option<i64>,
}

pub enum Lookup<'a> {
    Task(&'a str),
    Charge(&'a str),
    Operation(&'a str),
}

pub async fn snapshot(pool: &SqlitePool, team: &str, key: Lookup<'_>) -> Result<Option<Snapshot>> {
    let (filter, id) = match key {
        Lookup::Task(id) => ("j.task_id=?", id),
        Lookup::Charge(id) => ("c.id=?", id),
        Lookup::Operation(id) => ("j.operation_id=? ORDER BY j.position", id),
    };
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    settlement::reconcile(&mut tx, team).await?;
    // Worker 可能随时写入终态。回执、任务和画布版本必须来自对账后的同一个快照。
    let row = sqlx::query_as::<_, Snapshot>(&format!(
        "SELECT r.*, t.*, CASE WHEN p.id IS NOT NULL THEN COALESCE(p.revision,1) END AS canvas_revision
         FROM ({SELECT} AND {filter} LIMIT 1) r
         JOIN ({}) t ON t.user_id=r.team_id AND t.id=r.task_id
         LEFT JOIN canvas_projects p ON p.user_id=r.team_id AND p.id=r.canvas_id",
        repo::TASK_SELECT
    ))
    .bind(team)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn dispatch(pool: &SqlitePool, team: &str, member: &str, id: &str) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    crate::repo_team_ai::check_member(&mut tx, team, member, false, true)
        .await
        .map_err(|_| LedgerError::Forbidden)?;
    check_budget(&mut tx, team, member, 0).await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT t.status FROM rs_team_jobs j JOIN tasks t ON t.id=j.task_id AND t.user_id=j.team_id
        WHERE j.team_id=? AND j.member_id=? AND j.task_id=? AND j.scene='assistant'
        AND NOT EXISTS(SELECT 1 FROM rs_legacy_holds WHERE kind='task' AND owner_id=t.user_id AND identity=t.id)",
    )
    .bind(team)
    .bind(member)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if status.is_none() {
        return Err(LedgerError::NotFound);
    }
    if status.as_deref() == Some("held") {
        sqlx::query("UPDATE tasks SET status='queued',stage='queued',updated_at=? WHERE id=? AND user_id=? AND status='held'")
            .bind(Utc::now().to_rfc3339()).bind(id).bind(team).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 只有本机创建的团队回执可以选择系统凭据。不能根据传入的任务正文选择目录。
pub async fn execution(
    pool: &SqlitePool,
    team: &str,
    task_id: &str,
) -> Result<Option<(bool, i64, String)>> {
    let active = crate::repo_team_ai::ACTIVE_MEMBER_SQL;
    Ok(sqlx::query_as(&format!(
        "SELECT j.hosted,c.config_revision,j.scene FROM rs_team_jobs j
        JOIN dxtv_team_generation_charges c ON j.task_id=c.task_id AND c.team_id=j.team_id AND c.member_id=j.member_id
        JOIN dxtv_team_members m ON j.team_id=m.team_id AND m.id=j.member_id
        LEFT JOIN dxtv_team_users u ON u.id=m.user_id
        WHERE j.team_id=? AND j.task_id=? AND c.status='reserved' AND {active}
        AND NOT EXISTS(SELECT 1 FROM rs_legacy_holds WHERE kind='charge' AND owner_id=c.team_id AND identity=c.id)
        AND m.role IN ('owner','admin','member','editor')",
    ))
    .bind(team)
    .bind(task_id)
    .fetch_optional(pool)
    .await?)
}

fn convert(err: DbError) -> LedgerError {
    match err {
        DbError::Sqlx(e) => LedgerError::Sql(e),
        _ => LedgerError::Review,
    }
}
fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
fn int(v: &Value, key: &str) -> i64 {
    v[key].as_i64().unwrap_or(0)
}

fn mark_node(doc: &mut Value, order: &Order, task: &str, position: usize) -> Result<()> {
    let source = order.copy_of.as_deref().unwrap_or(&order.node);
    let nodes = doc["nodes"].as_array_mut().ok_or(LedgerError::Review)?;
    let index = nodes
        .iter()
        .position(|n| n["id"] == source)
        .ok_or(LedgerError::Review)?;
    let mut index = index;
    if order.copy_of.is_some() {
        let mut node = nodes[index].clone();
        node["id"] = json!(order.node);
        let dx = (node["width"].as_f64().unwrap_or(400.0) + 32.0) * position as f64;
        if node["position"].is_object() {
            node["position"]["x"] = json!(node["position"]["x"].as_f64().unwrap_or(0.0) + dx);
        } else {
            node["x"] = json!(node["x"].as_f64().unwrap_or(0.0) + dx);
        }
        if let Some(meta) = node["metadata"].as_object_mut() {
            for key in [
                "taskId",
                "storageKey",
                "content",
                "generationEffectKeys",
                "assetId",
                "assetVersionId",
                "resultOrigin",
                "taskOutcome",
            ] {
                meta.remove(key);
            }
        }
        if let Some(data) = node.get_mut("data").and_then(Value::as_object_mut) {
            for key in ["result", "mediaUrl", "resourceId"] {
                data.remove(key);
            }
        }
        index = nodes.len();
        nodes.push(node);
    }
    let meta = &mut nodes[index]["metadata"];
    if meta.is_null() {
        *meta = json!({});
    }
    if !meta.is_object() {
        return Err(LedgerError::Review);
    }
    meta["taskId"] = json!(task);
    meta["taskType"] = json!(order.task.task_type);
    meta["taskStatus"] = json!("queued");
    meta["status"] = json!("loading");
    meta["generationSubmissionState"] = json!("accepted");
    if order.task.task_type == "team_upscale" {
        let data: Value =
            serde_json::from_str(&order.task.input_json).map_err(|_| LedgerError::Invalid)?;
        meta["generatedFromNodeId"] = data["upscale"]["sourceNodeId"].clone();
        meta["generatedFromProcessingNodeId"] = data["upscale"]["processorNodeId"].clone();
    }
    meta["taskProgress"] = json!(0);
    meta["taskOutcome"] = json!({"phase":"running","regenerate":"blocked","reason":"running"});
    if order.copy_of.is_some()
        && let Some(edges) = doc.get_mut("connections").and_then(Value::as_array_mut)
    {
        let added = edges
            .iter()
            .filter(|e| e["toNodeId"] == source || e["target"] == source)
            .map(|edge| {
                let mut edge = edge.clone();
                edge["id"] = json!(Uuid::new_v4().to_string());
                let key = if edge.get("toNodeId").is_some() {
                    "toNodeId"
                } else {
                    "target"
                };
                edge[key] = json!(order.node);
                edge
            })
            .collect::<Vec<_>>();
        edges.extend(added);
    }
    Ok(())
}

async fn insert(
    db: &mut SqliteConnection,
    sub: &Submission,
    order: &Order,
    position: usize,
    doc: &mut Value,
) -> Result<()> {
    let p = &order.pricing;
    let team = &sub.canvas.user_id;
    let canvas = &sub.canvas.id;
    let expected = p["rateRevision"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or(LedgerError::Invalid)?;
    let version: Option<i64> = sqlx::query_scalar(
        "SELECT json_extract(value_json,'$.revision') FROM system_settings WHERE key=?",
    )
    .bind(&order.setting)
    .fetch_optional(&mut *db)
    .await?;
    if version != Some(expected) {
        return Err(LedgerError::Review);
    }
    if sub.scene == "transcription" {
        let version:Option<i64>=sqlx::query_scalar("SELECT json_extract(value_json,'$.revision') FROM system_settings WHERE key='team_transcription_model_catalog'")
            .fetch_optional(&mut *db).await?;
        if version != Some(order.config_revision) {
            return Err(LedgerError::Review);
        }
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM dxtv_team_generation_charges
             WHERE team_id=? AND member_id=? AND canvas_id=? AND node_id=?
             AND kind='transcription' AND status='reserved')",
        )
        .bind(team)
        .bind(&sub.member)
        .bind(canvas)
        .bind(&order.node)
        .fetch_one(&mut *db)
        .await?;
        if pending {
            return Err(LedgerError::Review);
        }
    }
    if order.bind {
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM dxtv_team_generation_charges
            WHERE team_id=? AND canvas_id=? AND node_id=? AND status='reserved')",
        )
        .bind(team)
        .bind(canvas)
        .bind(&order.node)
        .fetch_one(&mut *db)
        .await?;
        if busy {
            return Err(LedgerError::Review);
        }
    }
    let binding = if order.bind {
        vec![CreateTaskBindingInput {
            task_id: String::new(),
            canvas_project_id: canvas.clone(),
            node_id: order.node.clone(),
            target_type: "canvas_node".into(),
            target_field: "result".into(),
        }]
    } else {
        vec![]
    };
    let mut input = order.task.clone();
    let op = if position == 0 {
        sub.operation.clone()
    } else {
        format!("rs-child:{}:{position}", sub.operation)
    };
    input.client_operation_id = Some(op.clone());
    let task = repo::enqueue_in(db, team, input, &sub.digest, binding)
        .await
        .map_err(convert)?;
    if task.status != "queued" {
        return Err(LedgerError::Invalid);
    }
    if order.held {
        sqlx::query("UPDATE tasks SET status='held',stage='held' WHERE id=?")
            .bind(&task.id)
            .execute(&mut *db)
            .await?;
    }
    if order.bind {
        mark_node(doc, order, &task.id, position)?;
    }
    let id = Uuid::new_v4().to_string();
    let stamp = Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO rs_team_jobs(task_id,team_id,member_id,operation_id,position,scene,request_hash,hosted,batch,bind,source_revision)
       VALUES (?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&task.id).bind(team).bind(&sub.member).bind(&sub.operation).bind(position as i64)
        .bind(&sub.scene).bind(&sub.digest).bind(sub.hosted).bind(sub.batch).bind(order.bind).bind(sub.canvas.revision)
        .execute(&mut *db).await?;
    sqlx::query("INSERT INTO dxtv_team_generation_charges (
        id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,status,
        kind,model_key,resolution,aspect_ratio,generate_audio,has_mask,transparent_background,quality,
        image_reference_key,media_reference_snapshot,audio_voice,audio_format,audio_speed,audio_pitch,audio_volume,
        text_characters,points_per_thousand,api_cost_micros_per_thousand,duration_ms,points,points_per_second,
        api_cost_micros,api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
        VALUES (?,?,?,?,?,?,?,?,0,'reserved',?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(team).bind(&sub.member).bind(&op).bind(&sub.digest).bind(canvas).bind(&order.node).bind(&task.id)
        .bind(string(p,"kind")).bind(string(p,"modelKey")).bind(string(p,"resolution")).bind(string(p,"aspectRatio"))
        .bind(p["generateAudio"]==true).bind(p["hasMask"]==true).bind(p["transparentBackground"]==true).bind(string(p,"quality"))
        .bind(string(p,"imageReferenceKey")).bind(string(p,"mediaReferenceSnapshot")).bind(string(p,"audioVoice")).bind(string(p,"audioFormat"))
        .bind(string(p,"audioSpeed")).bind(string(p,"audioPitch")).bind(string(p,"audioVolume")).bind(int(p,"textCharacters"))
        .bind(int(p,"pointsPerThousand")).bind(int(p,"apiCostMicrosPerThousand")).bind(int(p,"durationMs")).bind(int(p,"points"))
        .bind(int(p,"pointsPerSecond")).bind(int(p,"apiCostMicros")).bind(int(p,"apiCostMicrosPerSec")).bind(expected)
        .bind(order.config_revision).bind(sub.canvas.revision).bind(&stamp).bind(&stamp)
        .execute(&mut *db).await?;
    if sub.scene == "workflow" {
        crate::repo_team_workflows::accept_step(
            db,
            team,
            &sub.member,
            &op,
            canvas,
            &order.node,
            &task.id,
            &id,
        )
        .await
        .map_err(convert)?;
    }
    Entry {
        operation: &format!("reserve:{id}"),
        kind: "reserve",
        actor: &sub.member,
        amount: -int(p, "points"),
        note: "",
        member: &sub.member,
        charge: &id,
        source: "",
        corrected: None,
    }
    .record(db, team)
    .await?;
    Ok(())
}

pub async fn submit(pool: &SqlitePool, mut sub: Submission) -> Result<(Vec<Record>, bool)> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let team = &sub.canvas.user_id;
    crate::repo_team_ai::check_member(&mut tx, team, &sub.member, false, true)
        .await
        .map_err(|_| LedgerError::Forbidden)?;
    let old = operation_rows(&mut tx, team, &sub.operation).await?;
    if !old.is_empty() {
        if old.iter().any(|r| {
            r.member_id != sub.member
                || r.request_hash != sub.digest
                || r.scene != sub.scene
                || r.batch != sub.batch
        }) {
            return Err(LedgerError::OperationConflict);
        }
        tx.commit().await?;
        return Ok((old, true));
    }
    // Go batches store independent child identities. The child order's unique
    // constraint cannot prevent an entire old batch from being issued again.
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM rs_schema_migrations WHERE version=1 AND source_version=59)",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        let upscale = format!(
            "upscale-batch:{}",
            hex::encode(Sha256::digest(format!("team-upscale-batch-v1\0{team}\0{}", sub.operation)))
        );
        let occupied = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM dxtv_team_generation_batches
              WHERE team_id=?1 AND operation_id IN (?2,?3)
              UNION ALL SELECT 1 FROM dxtv_team_generation_charges WHERE team_id=?1 AND operation_id=?2)",
        )
        .bind(team)
        .bind(&sub.operation)
        .bind(upscale)
        .fetch_one(&mut *tx)
        .await?;
        if occupied {
            return Err(LedgerError::OperationConflict);
        }
    }
    if sub.items.is_empty()
        || sub.items.len() > 24
        || sub.operation.is_empty()
        || sub.digest.is_empty()
    {
        return Err(LedgerError::Invalid);
    }
    let total = sub.items.iter().try_fold(0i64, |sum, i| {
        let points = i.pricing["points"]
            .as_i64()
            .filter(|p| *p >= 0)
            .ok_or(LedgerError::Invalid)?;
        sum.checked_add(points).ok_or(LedgerError::Overflow)
    })?;
    check_budget(&mut tx, team, &sub.member, total).await?;
    let current: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM canvas_projects WHERE user_id=? AND id=?")
            .bind(team)
            .bind(&sub.canvas.id)
            .fetch_optional(&mut *tx)
            .await?;
    if current != Some(sub.canvas.revision) {
        return Err(LedgerError::Review);
    }
    change_balance(&mut tx, team, -total).await?;
    let mut doc: Value =
        serde_json::from_str(&sub.canvas.payload_json).map_err(|_| LedgerError::Review)?;
    for (position, order) in sub.items.iter().enumerate() {
        insert(&mut tx, &sub, order, position, &mut doc).await?;
    }
    let rows = operation_rows(&mut tx, team, &sub.operation).await?;
    if sub.items.iter().any(|o| o.bind) {
        sub.canvas.payload_json = doc.to_string();
        repo_team_canvas::save_canvas_tx(&mut tx, sub.canvas, None, false)
            .await
            .map_err(convert)?;
    }
    tx.commit().await?;
    Ok((rows, false))
}

pub async fn reconcile(pool: &SqlitePool, team: &str) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    settlement::reconcile(&mut tx, team).await?;
    tx.commit().await?;
    Ok(())
}
