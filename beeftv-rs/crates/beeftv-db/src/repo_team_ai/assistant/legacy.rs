//! Go v59 team turns and their receipts remain immutable. This module never imports
//! a pending quote into the Rust dispatch queue or resumes the old host.
mod durable;
mod proof;
use super::{Result, Turn, check_member};
use crate::{Database, DbError, models::TeamMemberRow};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

const BIND: &str = "__assistant_session_binding__";

fn digest(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}
fn error() -> DbError {
    DbError::Conflict("旧版助手回执不完整或不一致，已停止读取，请核对原记录".into())
}
fn missing() -> DbError {
    DbError::NotFound("未找到当前成员的历史对话".into())
}
pub fn read_only() -> DbError {
    DbError::Conflict("旧版对话仅供查阅，请新建对话后继续".into())
}

pub fn is_legacy_session(sid: &str) -> bool {
    sid.strip_prefix("durable:")
        .is_some_and(|s| Uuid::parse_str(s).is_ok_and(|id| id.to_string() == s))
}

async fn exists(db: &mut SqliteConnection) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='dxtv_team_assistant_turns')")
          .fetch_one(db).await?)
}

async fn lookup(db: &mut SqliteConnection, m: &TeamMemberRow, id: &str) -> Result<Turn> {
    check_member(db, &m.team_id, &m.id, false, false).await?;
    if !exists(db).await? {
        return Err(missing());
    }
    let t:Turn=sqlx::query_as(
        "SELECT t.id turn_id,t.canvas_id,t.permission,t.state,'' session_id,1 read_only
         FROM dxtv_team_assistant_turns t JOIN canvas_projects c ON c.user_id=t.team_id AND c.id=t.canvas_id
         WHERE t.id=? AND t.member_id=? AND t.team_id=?
         AND NOT EXISTS(SELECT 1 FROM team_ai_turns WHERE id=t.id)",
    ).bind(id).bind(&m.id).bind(&m.team_id).fetch_optional(db).await?.ok_or_else(missing)?;
    if !matches!(t.state.as_str(), "open" | "closed")
        || !matches!(t.permission.as_str(), "read" | "edit")
    {
        return Err(error());
    }
    Ok(t)
}

pub(super) async fn turn(pool: &SqlitePool, m: &TeamMemberRow, id: &str) -> Result<Turn> {
    let mut tx = pool.begin().await?;
    let t = lookup(&mut tx, m, id).await?;
    tx.commit().await?;
    Ok(t)
}

#[derive(FromRow)]
struct Binding {
    id: String,
    permission: String,
    state: String,
    created: String,
    updated: String,
    payload_hash: String,
    result_json: String,
}

impl Binding {
    fn session(&self) -> Result<String> {
        let value: Value = serde_json::from_str(&self.result_json).map_err(|_| error())?;
        let sid = value["sessionId"].as_str().ok_or_else(error)?;
        if !is_legacy_session(sid) || digest(sid) != self.payload_hash {
            return Err(error());
        }
        Ok(sid.to_owned())
    }
}

async fn bindings(
    db: &mut SqliteConnection,
    m: &TeamMemberRow,
    canvas: &str,
) -> Result<Vec<Binding>> {
    if !exists(db).await? {
        return Ok(vec![]);
    }
    check_member(db, &m.team_id, &m.id, false, false).await?;
    Ok(sqlx::query_as(
      "SELECT t.id,t.permission,t.state,CAST(t.created_at AS TEXT) created,CAST(t.updated_at AS TEXT) updated,
       o.payload_hash,r.result_json FROM dxtv_team_assistant_turns t
       JOIN canvas_projects c ON c.user_id=t.team_id AND c.id=t.canvas_id
       JOIN dxtv_team_assistant_operations o ON o.turn_id=t.id AND o.operation_id=?
         AND o.operation='assistant.session.bind' AND o.expected_revision=0
       JOIN dxtv_team_assistant_receipts r ON r.turn_id=o.turn_id AND r.operation_id=o.operation_id
         AND r.operation=o.operation AND r.payload_hash=o.payload_hash AND r.expected_revision=o.expected_revision
       WHERE t.team_id=? AND t.member_id=? AND t.canvas_id=? AND t.state IN ('open','closed')
         AND t.permission IN ('read','edit') AND NOT EXISTS(SELECT 1 FROM team_ai_turns x WHERE x.id=t.id)
       ORDER BY t.created_at,t.id",
    ).bind(BIND).bind(&m.team_id).bind(&m.id).bind(canvas).fetch_all(db).await?)
}

pub(super) async fn listed(
    db: &mut SqliteConnection,
    m: &TeamMemberRow,
    canvas: &str,
) -> Result<Vec<Value>> {
    let mut index = BTreeMap::<String, (String, usize)>::new();
    for item in bindings(db, m, canvas).await? {
        // One inconsistent linkage cannot hide unrelated Rust sessions.
        if let Ok(sid) = item.session() {
            let (updated, n) = index.entry(sid).or_default();
            if *updated < item.updated {
                *updated = item.updated
            }
            *n += 1;
        }
    }
    Ok(index
        .into_iter()
        .map(|(sid, (updated, n))| {
            let date = updated.get(..10).unwrap_or_default();
            json!({"sessionId":sid,"title":format!("历史对话 {date}"),"turnCount":n,
           "updatedAt":updated,"readOnly":true})
        })
        .collect())
}

pub(super) async fn select(
    db: &mut SqliteConnection,
    m: &TeamMemberRow,
    canvas: &str,
    sid: &str,
) -> Result<()> {
    if !bindings(db, m, canvas)
        .await?
        .iter()
        .any(|b| b.session().as_deref().ok() == Some(sid))
    {
        return Err(missing());
    }
    // A pointer is sufficient for the existing session picker. History stays in the old tables.
    sqlx::query(
        "INSERT INTO team_ai_sessions(id,team_id,member_id,canvas_id,active,created_at,updated_at)
         VALUES(?,?,?,?,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP) ON CONFLICT(id) DO NOTHING",
    )
    .bind(sid)
    .bind(&m.team_id)
    .bind(&m.id)
    .bind(canvas)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn model_info(pool: &SqlitePool, m: &TeamMemberRow, id: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let t = lookup(&mut tx, m, id).await?;
    let (calls, _) = proof::models(&mut tx, m, &t.canvas_id, id).await?;
    let proposals = proof::proposals(&mut tx, id).await?;
    tx.commit().await?;
    Ok(json!({"calls":calls,"proposals":proposals,"readOnly":true}))
}

pub async fn receipt(pool: &SqlitePool, m: &TeamMemberRow, id: &str, op: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    lookup(&mut tx, m, id).await?;
    let item: Option<(String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT o.operation,o.payload_hash,o.expected_revision,r.result_json
         FROM dxtv_team_assistant_operations o LEFT JOIN dxtv_team_assistant_receipts r ON
          r.turn_id=o.turn_id AND r.operation_id=o.operation_id AND r.operation=o.operation
          AND r.payload_hash=o.payload_hash AND r.expected_revision=o.expected_revision
         WHERE o.turn_id=? AND o.operation_id=?",
    )
    .bind(id)
    .bind(op)
    .fetch_optional(&mut *tx)
    .await?;
    let (name, hash, rev, raw) =
        item.ok_or_else(|| DbError::NotFound("未找到该操作回执".into()))?;
    let result: Value = serde_json::from_str(&raw.ok_or_else(error)?).map_err(|_| error())?;
    if op == BIND {
        let sid = result["sessionId"].as_str().ok_or_else(error)?;
        if name != "assistant.session.bind"
            || rev != 0
            || !is_legacy_session(sid)
            || digest(sid) != hash
        {
            return Err(error());
        }
    }
    tx.commit().await?;
    Ok(
        json!({"operationId":op,"operation":name,"payloadHash":hash,"expectedRevision":rev,"result":result,"replayed":true}),
    )
}

pub async fn history(
    database: &Database,
    m: &TeamMemberRow,
    canvas: &str,
    sid: &str,
) -> Result<Value> {
    let mut tx = database.pool().begin().await?;
    let rows: Vec<_> = bindings(&mut tx, m, canvas)
        .await?
        .into_iter()
        .filter(|b| b.session().as_deref().ok() == Some(sid))
        .collect();
    if rows.is_empty() {
        return Err(missing());
    }
    let mut views = vec![];
    for t in rows {
        let (calls, reply) = proof::models(&mut tx, m, canvas, &t.id).await?;
        let proposals = proof::proposals(&mut tx, &t.id).await?;
        let pending = proposals
            .iter()
            .any(|p| matches!(p["state"].as_str(), Some("quoted" | "confirmed")))
            || calls.iter().any(|c| c["chargeStatus"] == "reserved");
        let ops:Vec<(String,String)>=sqlx::query_as(
            "SELECT o.operation_id,o.operation FROM dxtv_team_assistant_operations o
             JOIN dxtv_team_assistant_receipts r ON r.turn_id=o.turn_id AND r.operation_id=o.operation_id
               AND r.payload_hash=o.payload_hash AND r.expected_revision=o.expected_revision AND r.operation=o.operation
             WHERE o.turn_id=? AND o.operation_id<>? ORDER BY o.created_at,o.operation_id",
        ).bind(&t.id).bind(BIND).fetch_all(&mut *tx).await?;
        let receipts: Vec<_> = ops
            .into_iter()
            .map(|(id, name)| json!({"operationId":id,"operation":name}))
            .collect();
        let err = if pending || t.state == "open" {
            Some("旧版回合尚未完成，未恢复执行或重新扣费。")
        } else {
            None
        };
        let permission = if t.permission == "edit" {
            "canvas"
        } else {
            "read-only"
        };
        views.push(json!({"turnId":t.id,"sessionId":sid,"permissionMode":permission,"createdAt":t.created,
            "userText":"","reply":reply,"toolCalls":[],"reasoning":[],"proposals":[],"attachments":[],
            "references":[],"selectedNodeIds":[],"error":err,"cancelled":false,"readOnly":true,
            "modelCalls":calls,"modelProposals":proposals,"operationReceipts":receipts,"state":t.state}));
    }
    tx.commit().await?;
    if let Some(texts) =
        durable::history(database.data_dir(), &m.team_id, &m.id, canvas, sid).await?
    {
        let mut by_id = HashMap::new();
        for body in &texts {
            let Some(turn) = body["turnId"].as_str() else {
                continue;
            };
            if body["sessionId"]
                .as_str()
                .is_some_and(|actual| actual != sid)
                || by_id.insert(turn, body).is_some()
            {
                return Err(error());
            }
        }
        for view in &mut views {
            if let Some(original) = view["turnId"].as_str().and_then(|id| by_id.get(id)) {
                for field in [
                    "userText",
                    "requestId",
                    "createdAt",
                    "cancelled",
                    "error",
                    "errorReason",
                    "reply",
                ] {
                    if let Some(v) = original
                        .get(field)
                        .filter(|v| !v.is_null() && v.as_str() != Some(""))
                    {
                        view[field] = v.clone();
                    }
                }
            }
        }
    }
    Ok(json!({"sessionId":sid,"turns":views,"active":null,"readOnly":true}))
}
