//! A continuation watches exactly the tasks on one confirmed order, never resubmits them.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Submission {
    pub operation_id: String,
    pub output_node_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub source_node_id: String,
    pub submissions: Vec<Submission>,
}

#[derive(Clone, FromRow)]
pub struct Entry {
    pub id: String,
    pub user_id: String,
    pub canvas_id: String,
    pub session_id: String,
    pub proposal_id: String,
    pub source_turn_id: String,
    pub permission_mode: String,
    pub scope_rev: i64,
    pub kind: String,
    pub request_id: String,
    pub turn_id: String,
    pub state: String,
    pub source_json: String,
    pub manifest_json: String,
    pub task_json: String,
    pub node_json: String,
    pub message: String,
    pub updated_at: String,
    pub created_at: String,
}
impl Entry {
    pub fn view(&self) -> Result<Value> {
        Ok(
            json!({"id":self.id,"canvasId":self.canvas_id,"sessionId":self.session_id,"proposalId":self.proposal_id,
            "sourceTurnId":self.source_turn_id,"requestId":self.request_id,"turnId":self.turn_id,
            "message":self.message,"permissionMode":self.permission_mode,"state":self.state,
            "kind":self.kind,"taskIds":parse(&self.task_json)?,"nodeIds":parse(&self.node_json)?,
            "createdAt":self.created_at,"updatedAt":self.updated_at}),
        )
    }
}
fn invalid() -> DbError {
    DbError::Invalid("自动续作清单与生成提议不符".into())
}

pub(super) async fn schema(db: &mut SqliteConnection) -> Result<()> {
    sqlx::query("CREATE TABLE IF NOT EXISTS rs_assistant_continuations (
        id TEXT PRIMARY KEY,user_id TEXT NOT NULL,canvas_id TEXT NOT NULL,session_id TEXT NOT NULL,
        proposal_id TEXT NOT NULL,source_turn_id TEXT NOT NULL,permission_mode TEXT NOT NULL,scope_rev INTEGER NOT NULL,
        request_id TEXT NOT NULL,turn_id TEXT NOT NULL DEFAULT '',kind TEXT NOT NULL,state TEXT NOT NULL,
        source_json TEXT NOT NULL,manifest_json TEXT NOT NULL DEFAULT '{}',task_json TEXT NOT NULL DEFAULT '[]',
        node_json TEXT NOT NULL DEFAULT '[]', message TEXT NOT NULL DEFAULT '',updated_at TEXT NOT NULL,created_at TEXT NOT NULL,
        UNIQUE(user_id,proposal_id))").execute(&mut *db).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS rs_assistant_waiting ON rs_assistant_continuations(user_id,state,session_id)")
        .execute(db).await?;
    Ok(())
}
pub async fn arm(pool: &SqlitePool, t: &Turn, order: &Value) -> Result<Entry> {
    if t.intent_revoked
        || t.status != "completed"
        || t.permission_mode == "read-only"
        || order["sourceTurnId"] != t.id
        || order["canvasId"] != t.canvas_id
    {
        return Err(changed());
    }
    let nodes = order["nodeIds"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let proposal = order["proposalId"].as_str().ok_or_else(invalid)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let prior: Option<Entry> = sqlx::query_as(
        "SELECT * FROM rs_assistant_continuations WHERE user_id=? AND proposal_id=?",
    )
    .bind(&t.user_id)
    .bind(proposal)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(row) = prior {
        if row.source_turn_id != t.id {
            return Err(changed());
        }
        return Ok(row);
    }
    let id = identity("continuation");
    let row=sqlx::query_as("INSERT INTO rs_assistant_continuations(id,user_id,canvas_id,session_id,proposal_id,source_turn_id,permission_mode,scope_rev,request_id,kind,state,source_json,node_json,created_at,updated_at)
        SELECT ?1,t.user_id,t.canvas_id,t.session_id,g.id,t.id,t.permission_mode,t.scope_rev,?2,?3,'waiting',?4,?4,?5,?5
        FROM rs_assistant_turns t JOIN rs_assistant_context c ON c.user_id=t.user_id AND c.session_id=t.session_id AND c.scope_rev=t.scope_rev
        JOIN operation_generation_orders g ON g.user_id=t.user_id AND g.turn_id=t.id AND g.canvas_id=t.canvas_id
        WHERE g.id=?6 AND t.user_id=?7 AND t.id=?8 AND g.status IN ('pending','approved','submitted') AND t.status='completed' AND t.intent_revoked=0
          AND COALESCE(json_extract(t.output_json,'$.undone'),0)=0 RETURNING *")
        .bind(&id).bind(format!("generation_{id}")).bind(order["kind"].as_str()).bind(json!(nodes).to_string())
        .bind(now()).bind(proposal).bind(&t.user_id).bind(&t.id).fetch_optional(&mut *tx).await?.ok_or_else(changed)?;
    tx.commit().await?;
    Ok(row)
}

pub async fn get(pool: &SqlitePool, user: &str, id: &str) -> Result<Entry> {
    sqlx::query_as("SELECT * FROM rs_assistant_continuations WHERE id=? AND user_id=?")
        .bind(id)
        .bind(user)
        .fetch_optional(pool)
        .await?
        .ok_or_else(missing)
}
pub async fn open(
    pool: &SqlitePool,
    user: &str,
    canvas: Option<&str>,
    session: Option<&str>,
) -> Result<Vec<Entry>> {
    Ok(sqlx::query_as("SELECT * FROM rs_assistant_continuations WHERE user_id=?1 AND (?2 IS NULL OR canvas_id=?2) AND (?3 IS NULL OR session_id=?3)
          AND state IN ('waiting','claimed','running') ORDER BY created_at")
        .bind(user).bind(canvas).bind(session).fetch_all(pool).await?)
}

fn valid_manifest(row: &Entry, m: &Manifest) -> Result<()> {
    let list: Vec<String> = serde_json::from_str(&row.source_json).map_err(|_| invalid())?;
    if !list.contains(&m.source_node_id) || !(1..=8).contains(&m.submissions.len()) {
        return Err(invalid());
    }
    let prefix = format!("proposal:{}:{}", row.proposal_id, m.source_node_id);
    let mut seen = HashSet::new();
    for (i, sub) in m.submissions.iter().enumerate() {
        let name = if m.submissions.len() == 1 {
            prefix.clone()
        } else {
            format!("{prefix}:{i}")
        };
        if sub.operation_id != name
            || !(1..=8).contains(&sub.output_node_ids.len())
            || sub
                .output_node_ids
                .iter()
                .any(|n| n.trim().is_empty() || n.len() > 256 || !seen.insert(n))
        {
            return Err(invalid());
        }
    }
    Ok(())
}
pub async fn manifest(pool: &SqlitePool, user: &str, id: &str, m: Manifest) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row:Entry=sqlx::query_as("SELECT r.* FROM rs_assistant_continuations r JOIN rs_assistant_context c ON r.user_id=c.user_id AND r.session_id=c.session_id AND r.scope_rev=c.scope_rev WHERE r.user_id=? AND r.id=?")
        .bind(user).bind(id).fetch_optional(&mut *tx).await?.ok_or_else(missing)?;
    valid_manifest(&row, &m)?;
    let mut manifests: BTreeMap<String, Manifest> =
        serde_json::from_str(&row.manifest_json).map_err(|_| invalid())?;
    if let Some(prior) = manifests.get(&m.source_node_id) {
        if prior != &m {
            return Err(changed());
        }
        return Ok(());
    }
    if row.state != "waiting" {
        return Err(changed());
    }
    let existing: HashSet<&str> = manifests
        .values()
        .flat_map(|m| m.submissions.iter())
        .flat_map(|s| s.output_node_ids.iter().map(String::as_str))
        .collect();
    if m.submissions
        .iter()
        .flat_map(|s| s.output_node_ids.iter())
        .any(|n| existing.contains(n.as_str()))
    {
        return Err(invalid());
    }
    manifests.insert(m.source_node_id.clone(), m);
    sqlx::query("UPDATE rs_assistant_continuations SET manifest_json=?,updated_at=? WHERE id=? AND user_id=? AND state='waiting'")
        .bind(json!(manifests).to_string()).bind(now()).bind(id).bind(user).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn bind(db: &mut SqliteConnection, a: &Admission<'_>, turn: &str) -> Result<()> {
    let n=sqlx::query("UPDATE rs_assistant_continuations SET turn_id=?,state='running',updated_at=? WHERE id=? AND user_id=? AND canvas_id=? AND session_id=? AND request_id=? AND permission_mode=? AND state='claimed'
        AND scope_rev=(SELECT scope_rev FROM rs_assistant_context WHERE session_id=? AND user_id=?)")
        .bind(turn).bind(now()).bind(a.continuation).bind(a.user).bind(a.canvas).bind(a.session)
        .bind(a.request).bind(a.permission).bind(a.session).bind(a.user).execute(db).await?;
    if n.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}
pub(super) async fn settle(db: &mut SqliteConnection, t: &Turn, ok: bool) -> Result<()> {
    sqlx::query("UPDATE rs_assistant_continuations SET state=?,updated_at=? WHERE user_id=? AND id=? AND turn_id=? AND state='running'")
        .bind(if ok{"done"}else{"cancelled"}).bind(now()).bind(&t.user_id).bind(&t.continuation_id).bind(&t.id).execute(db).await?;
    Ok(())
}
pub async fn verify(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    turn: &str,
    session: &str,
) -> Result<()> {
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_continuations r
        JOIN rs_assistant_context c ON r.user_id=c.user_id AND r.session_id=c.session_id AND r.scope_rev=c.scope_rev
        JOIN rs_assistant_turns t ON t.user_id=r.user_id AND t.id=r.turn_id AND t.continuation_id=r.id AND t.session_id=r.session_id
        WHERE r.user_id=? AND r.id=? AND r.turn_id=? AND r.session_id=? AND r.state='running' AND t.intent_revoked=0 AND t.status IN ('running','finalizing'))")
        .bind(user).bind(id).bind(turn).bind(session).fetch_one(pool).await?;
    if !valid {
        return Err(changed());
    }
    Ok(())
}
pub(super) async fn invalidate_in(
    db: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    session: &str,
) -> Result<Vec<String>> {
    // Also invalidate a delayed approval that has not armed a continuation yet.
    let sources:Vec<String>=sqlx::query_scalar("UPDATE rs_assistant_turns SET intent_revoked=1,updated_at=?1 WHERE user_id=?2 AND canvas_id=?3 AND (?4='' OR session_id=?4) AND intent_revoked=0 AND (status='completed' OR continuation_id!='') RETURNING id")
        .bind(now()).bind(user).bind(canvas).bind(session).fetch_all(&mut *db).await?;
    for source in &sources {
        orders::invalidate(&mut *db, user, source).await?;
    }
    Ok(sqlx::query_scalar("UPDATE rs_assistant_continuations SET state='cancelled',updated_at=?1 WHERE user_id=?2 AND canvas_id=?3 AND (?4='' OR session_id=?4) AND state IN ('waiting','claimed','running') RETURNING request_id")
        .bind(now()).bind(user).bind(canvas).bind(session).fetch_all(&mut *db).await?)
}

pub async fn cancel(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    session: &str,
) -> Result<Vec<String>> {
    if canvas.trim().is_empty() {
        return Err(invalid());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let ids = invalidate_in(&mut tx, user, canvas, session).await?;
    tx.commit().await?;
    Ok(ids)
}
pub async fn abort(pool: &SqlitePool, user: &str, id: &str) -> Result<()> {
    sqlx::query("UPDATE rs_assistant_continuations SET state='cancelled',updated_at=? WHERE user_id=? AND id=? AND state IN ('waiting','claimed')")
        .bind(now()).bind(user).bind(id).execute(pool).await?;
    Ok(())
}
pub(super) async fn expire_session(
    db: &mut SqliteConnection,
    user: &str,
    session: &str,
) -> Result<()> {
    sqlx::query("UPDATE rs_assistant_continuations SET state='cancelled',updated_at=? WHERE user_id=? AND session_id=? AND state IN ('waiting','claimed','running')")
        .bind(now()).bind(user).bind(session).execute(db).await?;
    Ok(())
}
pub(super) async fn expire_turn(db: &mut SqliteConnection, user: &str, turn: &str) -> Result<()> {
    sqlx::query("UPDATE rs_assistant_continuations SET state='cancelled',updated_at=? WHERE user_id=? AND source_turn_id=? AND state IN ('waiting','claimed','running')")
        .bind(now()).bind(user).bind(turn).execute(db).await?;
    Ok(())
}
pub(super) async fn recover(pool: &SqlitePool, user: &str) -> Result<()> {
    sqlx::query("UPDATE rs_assistant_continuations SET state='waiting',updated_at=? WHERE user_id=? AND state='claimed' AND turn_id=''")
        .bind(now()).bind(user).execute(pool).await?;
    Ok(())
}
fn target_matches(meta: &Value, task: &str, result: &Value) -> bool {
    if meta["taskId"] != task || meta["status"] != "success" {
        return false;
    }
    let Some(key) = meta["storageKey"]
        .as_str()
        .and_then(|s| s.strip_prefix("resource:"))
        .filter(|k| !k.is_empty())
    else {
        return false;
    };
    result["resourceId"] == key
        || result["storageKey"] == meta["storageKey"]
        || result["outputs"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|v| v["resourceId"] == key || v["storageKey"] == meta["storageKey"])
        })
        || result["resourceIds"]
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v == key))
}

#[derive(FromRow)]
struct Receipt {
    id: String,
    status: String,
    kind: String,
    input_json: String,
    result_json: String,
}

/// Resolve the exact operation, bound output nodes, result and source scope before claiming.
/// Only an entirely committed claim is allowed to open an additional business turn.
pub async fn claim(pool: &SqlitePool, entry: &Entry) -> Result<Option<Entry>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let db = &mut *tx;
    let row:Option<Entry>=sqlx::query_as("SELECT r.* FROM rs_assistant_continuations r JOIN rs_assistant_context c ON c.user_id=r.user_id AND c.session_id=r.session_id AND r.scope_rev=c.scope_rev
        JOIN rs_assistant_turns t ON t.id=r.source_turn_id AND t.user_id=r.user_id AND t.status='completed' AND t.intent_revoked=0 AND t.scope_rev=c.scope_rev
        WHERE r.id=?1 AND r.user_id=?2 AND r.state='waiting' AND COALESCE(json_extract(t.output_json,'$.undone'),0)=0
        AND NOT EXISTS(SELECT 1 FROM rs_assistant_turns a WHERE a.user_id=r.user_id AND a.session_id=r.session_id AND a.status IN ('running','finalizing'))")
        .bind(&entry.id).bind(&entry.user_id).fetch_optional(&mut *db).await?;
    let Some(row) = row else { return Ok(None) };
    let raw:Option<(String,String)>=sqlx::query_as("SELECT g.order_json,p.payload_json FROM operation_generation_orders g JOIN canvas_projects p ON p.id=g.canvas_id AND p.user_id=g.user_id WHERE g.user_id=? AND g.id=? AND g.turn_id=? AND g.canvas_id=?")
        .bind(&row.user_id).bind(&row.proposal_id).bind(&row.source_turn_id).bind(&row.canvas_id)
        .fetch_optional(&mut *db).await?;
    let (order, canvas) = raw.ok_or_else(missing)?;
    let (order, canvas) = (parse(&order)?, parse(&canvas)?);
    let nodes = canvas["nodes"].as_array().ok_or_else(invalid)?;
    let mut row = row;
    if order["status"] == "submitted"
        && order["submittedNodeIds"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        row.source_json = order["submittedNodeIds"].to_string();
    }
    let sources: Vec<String> = serde_json::from_str(&row.source_json).map_err(|_| invalid())?;
    let mut manifests: BTreeMap<String, Manifest> =
        serde_json::from_str(&row.manifest_json).map_err(|_| invalid())?;
    if matches!(order["status"].as_str(), Some("cancelled" | "rejected")) {
        return Err(changed());
    }
    if order["status"] == "submitted" {
        for source in &sources {
            manifests.entry(source.clone()).or_insert_with(|| Manifest {
                source_node_id: source.clone(),
                submissions: vec![Submission {
                    operation_id: format!("proposal:{}:{source}", row.proposal_id),
                    output_node_ids: vec![source.clone()],
                }],
            });
        }
    }
    if manifests.len() != sources.len() {
        return Ok(None);
    }
    let mut task_ids = Vec::new();
    let mut outputs = Vec::new();
    let mut report = Vec::new();
    let mut waiting = false;
    for source in sources {
        let m = manifests.get(&source).ok_or_else(invalid)?;
        valid_manifest(&row, m)?;
        for submission in &m.submissions {
            let task:Option<Receipt>=sqlx::query_as("SELECT id,status,type AS kind,input_json,result_json FROM tasks WHERE user_id=? AND project_id=? AND client_operation_id=?")
                .bind(&row.user_id).bind(&row.canvas_id).bind(&submission.operation_id).fetch_optional(&mut *db).await?;
            let Some(task) = task else {
                waiting = true;
                continue;
            };
            let kind = order["targetViews"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["nodeId"] == source))
                .and_then(|item| item["kind"].as_str())
                .unwrap_or(&row.kind);
            if task.kind != format!("canvas_{kind}") {
                return Err(invalid());
            }
            let input = parse(&task.input_json)?;
            let meta = &input["metadata"];
            let expected = if meta["outputNodeIds"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
            {
                meta["outputNodeIds"].clone()
            } else {
                json!([meta["nodeId"]])
            };
            if meta["sourceNodeId"] != source || expected != json!(submission.output_node_ids) {
                return Err(invalid());
            }
            if order["status"] == "submitted"
                && !order["taskIds"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|v| v == &task.id))
            {
                return Err(invalid());
            }
            task_ids.push(task.id.clone());
            for id in &submission.output_node_ids {
                let target = nodes.iter().find(|v| v["id"] == *id).ok_or_else(changed)?;
                let data = &target["metadata"];
                if data["taskId"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty() && v != task.id)
                {
                    return Err(changed());
                }
                match task.status.as_str() {
                    "succeeded" => {
                        if data["status"] == "success"
                            && !target_matches(data, &task.id, &parse(&task.result_json)?)
                        {
                            return Err(changed());
                        }
                        if data["status"] != "success" {
                            waiting = true
                        }
                    }
                    "failed" | "cancelled" => {
                        if data["taskId"] != task.id
                            && data["taskClientOperationId"] != submission.operation_id
                        {
                            return Err(changed());
                        }
                    }
                    _ => waiting = true,
                }
                outputs.push(id.clone());
            }
            report.push(
                json!({"taskId":task.id,"status":task.status,"nodeIds":submission.output_node_ids}),
            );
        }
    }
    if waiting {
        let ids = json!(task_ids).to_string();
        if row.task_json != ids {
            sqlx::query("UPDATE rs_assistant_continuations SET task_json=?,updated_at=? WHERE id=? AND state='waiting'")
                .bind(ids).bind(now()).bind(&row.id).execute(&mut *db).await?;
        }
        tx.commit().await?;
        return Ok(None);
    }
    if task_ids.is_empty() || outputs.is_empty() {
        return Err(invalid());
    }
    let message = format!(
        "【自动继续】本次生成状态已更新。按当前制作计划检查每个任务与实际产物。失败或未知任务请先核对原单，不要重复提交。新的付费内容必须重新确认。\n{}",
        json!(report)
    );
    let claimed=sqlx::query_as("UPDATE rs_assistant_continuations SET state='claimed',manifest_json=?,task_json=?,node_json=?,message=?,updated_at=? WHERE id=? AND state='waiting' RETURNING *")
        .bind(json!(manifests).to_string()).bind(json!(task_ids).to_string()).bind(json!(outputs).to_string()).bind(message)
        .bind(now()).bind(&row.id).fetch_optional(&mut *db).await?;
    tx.commit().await?;
    Ok(claimed)
}
