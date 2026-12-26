//! Operation receipts and reversible document mutations for personal workspaces.
use crate::{DbError, models::CanvasProjectRow, repo_canvas};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};
mod history;
pub use history::{undo, writes};
mod orders;
pub use orders::*;

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS operation_clients (
            user_id TEXT NOT NULL,id TEXT NOT NULL,label TEXT NOT NULL,kind TEXT NOT NULL,
            mode TEXT NOT NULL,approval_mode TEXT NOT NULL,token_hash TEXT NOT NULL,
            created_at TEXT NOT NULL,revoked_at TEXT,PRIMARY KEY(user_id,id))",
        "CREATE TABLE IF NOT EXISTS operation_receipts (
            user_id TEXT NOT NULL,op_id TEXT NOT NULL,op TEXT NOT NULL,actor TEXT NOT NULL,
            client_id TEXT NOT NULL,turn_id TEXT NOT NULL,request_hash TEXT NOT NULL,
            result_json TEXT,created_at TEXT NOT NULL,PRIMARY KEY(user_id,op_id))",
        "CREATE TABLE IF NOT EXISTS operation_canvas_writes (
            user_id TEXT NOT NULL,canvas_id TEXT NOT NULL,op_id TEXT NOT NULL,actor TEXT NOT NULL,
            client_id TEXT NOT NULL,turn_id TEXT NOT NULL,before_json TEXT,after_json TEXT NOT NULL,
            public_json TEXT NOT NULL,undone INTEGER NOT NULL DEFAULT 0,created_at TEXT NOT NULL,
            PRIMARY KEY(user_id,op_id))",
        "CREATE INDEX IF NOT EXISTS idx_operation_canvas_recent ON operation_canvas_writes(user_id,canvas_id,actor,created_at DESC)",
        "CREATE INDEX IF NOT EXISTS idx_operation_turn ON operation_canvas_writes(user_id,turn_id,canvas_id)",
        "CREATE TABLE IF NOT EXISTS operation_generation_orders (
            user_id TEXT NOT NULL,id TEXT NOT NULL,actor TEXT NOT NULL,client_id TEXT NOT NULL,turn_id TEXT NOT NULL,
            canvas_id TEXT NOT NULL,status TEXT NOT NULL,order_json TEXT NOT NULL,created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,PRIMARY KEY(user_id,id))",
        "CREATE INDEX IF NOT EXISTS idx_operation_orders_recent ON operation_generation_orders(user_id,canvas_id,status,created_at DESC)"
    ] {sqlx::query(sql).execute(pool).await?;}
    Ok(())
}

pub async fn add_client(
    pool: &SqlitePool,
    user: &str,
    client: &Value,
    hash: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO operation_clients(user_id,id,label,kind,mode,approval_mode,token_hash,created_at)
        VALUES (?,?,?,?,?,?,?,?)",
    )
    .bind(user)
    .bind(client["id"].as_str())
    .bind(client["label"].as_str())
    .bind(client["kind"].as_str())
    .bind(client["mode"].as_str())
    .bind(client["approvalMode"].as_str())
    .bind(hash)
    .bind(client["createdAt"].as_str())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn turn_mode(
    pool: &SqlitePool,
    user: &str,
    turn: &str,
    canvas: &str,
) -> Result<String, DbError> {
    sqlx::query_scalar("SELECT t.permission_mode FROM rs_assistant_turns t JOIN rs_assistant_context c
        ON c.user_id=t.user_id AND c.canvas_id=t.canvas_id AND c.session_id=t.session_id AND c.scope_rev=t.scope_rev
        WHERE t.id=? AND t.user_id=? AND t.canvas_id=? AND t.intent_revoked=0 AND t.status IN ('running','finalizing')
        AND COALESCE(json_extract(t.output_json,'$.undone'),0)=0")
        .bind(turn).bind(user).bind(canvas).fetch_optional(pool).await?
        .ok_or_else(||DbError::Forbidden("当前会话已变化或助手轮次已结束".into()))
}

pub async fn linked_asset(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    asset: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM canvas_projects c JOIN projects p ON p.user_id=c.user_id AND p.id=c.project_id
        JOIN project_asset_links l ON l.project_id=p.id JOIN assets a ON a.id=l.asset_id AND a.user_id=c.user_id
        WHERE c.user_id=? AND c.id=? AND a.id=? AND a.status<>'archived')")
        .bind(user).bind(canvas).bind(asset).fetch_one(pool).await?)
}

pub async fn clients(pool: &SqlitePool, user: &str, id: Option<&str>) -> Result<Vec<Value>, DbError> {
    let rows = sqlx::query(
        "SELECT id,label,kind,mode,approval_mode,token_hash,created_at FROM operation_clients
        WHERE user_id=?1 AND revoked_at IS NULL AND (?2 IS NULL OR id=?2) ORDER BY created_at DESC",
    )
    .bind(user)
    .bind(id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            let s = |name: &str| row.try_get::<&str, _>(name);
            let mut detail = json!({"id":s("id")?,"label":s("label")?,"kind":s("kind")?,
          "mode":s("mode")?,"approvalMode":s("approval_mode")?,"createdAt":s("created_at")?});
            if id.is_some() {
                detail["tokenHash"] = json!(s("token_hash")?)
            }
            Ok(detail)
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Operation {
    pub user: String,
    pub op: String,
    pub id: String,
    pub actor: String,
    pub client: String,
    pub label: String,
    pub turn: String,
    pub hash: String,
}
impl Operation {
    pub fn response(&self, result: Value, replayed: bool) -> Value {
        let mut out = json!({"op":self.op,"opId":self.id,"caller":self.actor,"replayed":replayed});
        if let Some(revision) = result.get("revision") {
            out["revision"] = revision.clone()
        }
        out["result"] = result;
        out
    }
}

fn parse(s: &str) -> Result<Value, DbError> {
    serde_json::from_str(s).map_err(|_| DbError::Conflict("操作记录损坏，请核对原始记录".into()))
}

async fn lookup(db: &mut SqliteConnection, op: &Operation) -> Result<Option<Value>, DbError> {
    let Some(row) = sqlx::query(
        "SELECT op,actor,client_id,turn_id,request_hash,result_json FROM operation_receipts
        WHERE user_id=? AND op_id=?",
    )
    .bind(&op.user)
    .bind(&op.id)
    .fetch_optional(&mut *db)
    .await?
    else {
        let paid = matches!(op.op.as_str(), "canvas.generation.submit" | "canvas.generation.regenerate");
        if paid && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM agent_op_records
              WHERE user_id=?1 AND (op_id=?2 OR op_id='generation-order:go-'||?2))",
        )
        .bind(&op.user)
        .bind(&op.id)
        .fetch_one(db)
        .await?
        {
            return Err(DbError::Conflict("此操作标识已有旧版生成回执，已阻止重复提交".into()));
        }
        return Ok(None);
    };
    for (key, expected) in [
        ("op", &op.op),
        ("actor", &op.actor),
        ("client_id", &op.client),
        ("turn_id", &op.turn),
        ("request_hash", &op.hash),
    ] {
        // Automatic delivery and the UI use the same canonical task/node/output key.
        // Another authorized caller can inspect that effect but cannot apply it again.
        if op.op == "canvas.task.bind" && matches!(key, "actor" | "client_id" | "turn_id") {
            continue;
        }
        if row.try_get::<&str, _>(key)? != expected {
            return Err(DbError::Conflict("此操作标识已用于其他内容或身份".into()));
        }
    }
    let result = row
        .try_get::<Option<&str>, _>("result_json")?
        .ok_or_else(|| DbError::Conflict("同一操作正在执行或等待核对，请查询原操作".into()))?;
    Ok(Some(op.response(parse(result)?, true)))
}

pub async fn replay(pool: &SqlitePool, op: &Operation) -> Result<Option<Value>, DbError> {
    lookup(&mut *pool.acquire().await?, op).await
}

async fn record(
    db: &mut SqliteConnection,
    op: &Operation,
    result: Option<&Value>,
) -> Result<(), DbError> {
    sqlx::query("INSERT INTO operation_receipts (user_id,op_id,op,actor,client_id,turn_id,request_hash,result_json,created_at)
        VALUES (?,?,?,?,?,?,?,?,?)").bind(&op.user).bind(&op.id).bind(&op.op).bind(&op.actor)
        .bind(&op.client).bind(&op.turn).bind(&op.hash).bind(result.map(Value::to_string)).bind(Utc::now().to_rfc3339())
        .execute(db).await?;
    Ok(())
}

pub async fn claim(pool: &SqlitePool, op: &Operation) -> Result<Option<Value>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(prior) = lookup(&mut tx, op).await? {
        return Ok(Some(prior));
    }
    record(&mut tx, op, None).await?;
    tx.commit().await?;
    Ok(None)
}

pub async fn finish(pool: &SqlitePool, op: &Operation, result: Option<&Value>) -> Result<(), DbError> {
    let changed=sqlx::query(if result.is_some(){
        "UPDATE operation_receipts SET result_json=?4 WHERE user_id=?1 AND op_id=?2 AND request_hash=?3 AND result_json IS NULL"
    }else{
        "DELETE FROM operation_receipts WHERE user_id=?1 AND op_id=?2 AND request_hash=?3 AND result_json IS NULL AND ?4 IS NULL"
    }).bind(&op.user).bind(&op.id).bind(&op.hash).bind(result.map(Value::to_string)).execute(pool).await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("操作记录已发生变化".into()));
    }
    Ok(())
}

fn document(row: &CanvasProjectRow) -> Result<Value, DbError> {
    let mut v = parse(&row.payload_json)?;
    if !v.is_object() {
        return Err(DbError::Invalid("画布文档格式错误".into()));
    }
    for field in ["nodes", "connections"] {
        if v[field].is_null() {
            v[field] = json!([])
        }
        if !v[field].is_array() {
            return Err(DbError::Invalid("画布节点或连线格式错误".into()));
        }
    }
    v["id"] = json!(row.id);
    v["title"] = json!(row.title);
    v["projectId"] = json!(row.project_id);
    v["folderId"] = json!(row.library_folder_id);
    v["revision"] = json!(row.revision);
    v["createdAt"] = json!(row.created_at);
    v["updatedAt"] = json!(row.updated_at);
    Ok(v)
}

async fn ensure_owned_references(
    db: &mut SqliteConnection,
    user: &str,
    before: &Value,
    after: &Value,
) -> Result<(), DbError> {
    let mut old = std::collections::HashSet::new();
    let mut new = std::collections::HashSet::new();
    crate::repo_assets::references(before, "", &mut old, false)?;
    crate::repo_assets::references(after, "", &mut new, false)?;
    new.retain(|id| !old.contains(id));
    if !new.is_empty()
        && crate::repo_team_canvas::missing_resource(db, user, &json!(new).to_string()).await?
    {
        return Err(DbError::Forbidden("资源不在本工作区或尚未保存".into()));
    }
    Ok(())
}

pub async fn edit<F>(
    pool: &SqlitePool,
    op: &Operation,
    canvas: &str,
    expected: Option<i64>,
    create: Option<CanvasProjectRow>,
    change: F,
) -> Result<(Value, Option<CanvasProjectRow>), DbError>
where
    F: FnOnce(&mut Value) -> Result<Value, DbError> + Send,
{
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(prior) = lookup(&mut tx, op).await? {
        return Ok((prior, None));
    }
    if op.actor == "assistant" {
        orders::valid_turn(&mut tx, &op.user, canvas, &op.turn, false).await?
    }
    let current = repo_canvas::read_in(&mut tx, &op.user, canvas).await?;
    if current.is_some() && op.op == "canvas.create" {
        return Err(DbError::Conflict("画布已存在".into()));
    }
    if let (Some(row), Some(expected)) = (&current, expected)
        && row.revision != expected
    {
        return Err(DbError::RevisionConflict {
            expected,
            actual: row.revision,
        });
    }
    let row = current
        .as_ref()
        .or(create.as_ref())
        .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    if row.id != canvas || row.user_id != op.user {
        return Err(DbError::Forbidden("画布归属不匹配".into()));
    }
    let before = document(row)?;
    let mut next = before.clone();
    let mut result = change(&mut next)?;
    ensure_owned_references(&mut tx, &op.user, &before, &next).await?;
    if op.op == "canvas.node.bind_asset" {
        let payload = sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM assets WHERE id=? AND user_id=? AND status<>'archived'",
        )
        .bind(result["assetId"].as_str())
        .bind(&op.user)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DbError::Conflict("素材已变化，请重新读取".into()))?;
        let doc = parse(&payload)?;
        let mut refs = std::collections::HashSet::new();
        crate::repo_assets::references(&doc, "", &mut refs, false)?;
        if !refs.contains(result["resourceId"].as_str().unwrap_or_default()) {
            return Err(DbError::Conflict("素材已替换，未执行绑定".into()));
        }
    }
    if current.is_some()
        && (op.op == "canvas.task.bind" || result["duplicate"] == true)
        && before == next
    {
        result["canvasId"] = json!(canvas);
        result["revision"] = json!(row.revision);
        record(&mut tx, op, Some(&result)).await?;
        tx.commit().await?;
        return Ok((op.response(result, false), None));
    }
    let title = next["title"].as_str().unwrap_or(&row.title).to_owned();
    let saved = if current.is_some() {
        repo_canvas::save_in(
            &mut tx,
            &op.user,
            canvas,
            Some(title),
            Some(next.to_string()),
            Some(row.revision),
            if op.op == "canvas.task.bind" {
                "task.bind"
            } else {
                "commit"
            },
        )
        .await?
        .ok_or_else(|| DbError::NotFound("画布不存在".into()))?
    } else {
        let mut new = create.ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
        new.payload_json = next.to_string();
        new.title = title;
        repo_canvas::create_in(&mut tx, new).await?
    };
    result["canvasId"] = json!(saved.id);
    result["revision"] = json!(saved.revision);
    result["updatedAt"] = json!(saved.updated_at);
    if matches!(op.actor.as_str(), "assistant" | "external") {
        history::track(&mut tx, op, &saved, current.as_ref().map(|_| before)).await?;
    }
    record(&mut tx, op, Some(&result)).await?;
    tx.commit().await?;
    Ok((op.response(result, false), Some(saved)))
}
