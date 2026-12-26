//! 团队技能、助手与分镜的授权状态。画布写回与回执共用一个事务。
pub mod assistant;
mod skills;
pub use skills::*;

use crate::{DbError, models::CanvasProjectRow, repo_team_canvas};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for stmt in [
        "CREATE TABLE IF NOT EXISTS team_skill_grants (
            id TEXT PRIMARY KEY, team_id TEXT NOT NULL, member_id TEXT NOT NULL, skill_id TEXT NOT NULL,
            version_id TEXT NOT NULL, content_hash TEXT NOT NULL, revision INTEGER NOT NULL,
            active INTEGER NOT NULL, updated_by TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            UNIQUE(team_id,member_id,skill_id))",
        "CREATE TABLE IF NOT EXISTS team_ai_receipts (
            team_id TEXT NOT NULL,member_id TEXT NOT NULL,canvas_id TEXT NOT NULL,scope TEXT NOT NULL,
            operation_id TEXT NOT NULL,operation TEXT NOT NULL,payload_hash TEXT NOT NULL,expected_revision INTEGER NOT NULL,
            result_json TEXT NOT NULL,created_at TEXT NOT NULL,
            PRIMARY KEY(team_id,member_id,scope,operation_id))",
        "CREATE TABLE IF NOT EXISTS team_ai_turns (
            id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,canvas_id TEXT NOT NULL,
            permission TEXT NOT NULL,state TEXT NOT NULL DEFAULT 'open',session_id TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE TABLE IF NOT EXISTS team_ai_sessions (
            id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,canvas_id TEXT NOT NULL,
            title TEXT NOT NULL DEFAULT '',active INTEGER NOT NULL DEFAULT 1,created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS team_ai_active_session ON team_ai_sessions(team_id,member_id,canvas_id) WHERE active=1",
        "CREATE TABLE IF NOT EXISTS team_ai_calls (
            turn_id TEXT NOT NULL,call_id TEXT NOT NULL,session_id TEXT NOT NULL,request_id TEXT NOT NULL,
            hash TEXT NOT NULL,request_json TEXT NOT NULL,quote_json TEXT NOT NULL,state TEXT NOT NULL,
            task_id TEXT NOT NULL DEFAULT '',result_json TEXT NOT NULL DEFAULT '{}',created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL, PRIMARY KEY(turn_id,call_id))",
        "CREATE INDEX IF NOT EXISTS team_ai_calls_session ON team_ai_calls(session_id,created_at)",
    ]{sqlx::query(stmt).execute(&mut *tx).await?;}
    for (name, definition) in [
        ("is_private", "INTEGER NOT NULL DEFAULT 1"),
        ("current_version_id", "TEXT NOT NULL DEFAULT ''"),
        ("content_hash", "TEXT NOT NULL DEFAULT ''"),
    ] {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('skills') WHERE name=?)",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        if !present {
            sqlx::query(&format!(
                "ALTER TABLE skills ADD COLUMN {name} {definition}"
            ))
            .execute(&mut *tx)
            .await?;
        }
    }
    let sealed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('team_skill_grants') WHERE name='instruction_hash')")
        .fetch_one(&mut *tx).await?;
    if !sealed {
        sqlx::query(
            "ALTER TABLE team_skill_grants ADD COLUMN instruction_hash TEXT NOT NULL DEFAULT ''",
        )
        .execute(&mut *tx)
        .await?;
        let existing:Vec<(String,String)>=sqlx::query_as(
            "SELECT g.id,s.instruction FROM team_skill_grants g JOIN skills s ON g.skill_id=s.id
             WHERE g.active=1 AND g.content_hash=s.content_hash AND g.version_id=s.current_version_id AND s.instruction<>''"
        ).fetch_all(&mut *tx).await?;
        for (grant, instruction) in existing {
            sqlx::query("UPDATE team_skill_grants SET instruction_hash=? WHERE id=?")
                .bind(skills::hash(&instruction))
                .bind(grant)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

fn changed() -> DbError {
    DbError::Conflict("授权状态或目标已变化，请重新读取".into())
}

/// Unlinked Go members retain their own password. Once linked, only the active
/// account can authorize a session or generation, even if the old hash remains.
pub const ACTIVE_MEMBER_SQL: &str = "m.active=1 AND (
    (COALESCE(m.user_id,'')='' AND length(m.password_hash)=60
        AND substr(m.password_hash,1,4) IN ('$2a$','$2b$','$2y$'))
    OR (m.user_id<>'' AND u.active=1))";

pub(crate) async fn check_member(
    db: &mut SqliteConnection,
    team: &str,
    member: &str,
    admin: bool,
    write: bool,
) -> Result<(), DbError> {
    let exists:bool=sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_members m LEFT JOIN dxtv_team_users u ON u.id=m.user_id
        WHERE m.id=? AND m.team_id=? AND {ACTIVE_MEMBER_SQL}
        AND (m.role IN ('owner','admin') OR (?=0 AND m.role IN ('editor','member')) OR (?=0 AND m.role='viewer')))"
    )).bind(member).bind(team).bind(admin).bind(admin||write).fetch_one(db).await?;
    if !exists {
        return Err(changed());
    }
    Ok(())
}

pub async fn receipt(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    scope: &str,
    operation_id: &str,
) -> Result<Option<Value>, DbError> {
    read_receipt(
        &mut *pool.acquire().await?,
        team,
        member,
        scope,
        operation_id,
    )
    .await
}

async fn read_receipt(
    db: &mut SqliteConnection,
    team: &str,
    member: &str,
    scope: &str,
    operation_id: &str,
) -> Result<Option<Value>, DbError> {
    let row: Option<(String, String, i64, String)> = sqlx::query_as(
        "SELECT operation,payload_hash,expected_revision,result_json FROM team_ai_receipts
        WHERE team_id=? AND member_id=? AND scope=? AND operation_id=?",
    )
    .bind(team)
    .bind(member)
    .bind(scope)
    .bind(operation_id)
    .fetch_optional(db)
    .await?;
    row.map(|(op,hash,revision,raw)|{
        let result:Value=serde_json::from_str(&raw).map_err(|_|changed())?;
        Ok(json!({"operation":op,"operationId":operation_id,"payloadHash":hash,"expectedRevision":revision,"result":result,"replayed":true}))
    }).transpose()
}

pub struct Edit<'a> {
    pub member: &'a str,
    pub scope: &'a str,
    pub operation_id: &'a str,
    pub operation: &'a str,
    pub hash: &'a str,
    pub result: Value,
}

pub async fn commit_edit(
    pool: &SqlitePool,
    row: CanvasProjectRow,
    edit: Edit<'_>,
) -> Result<Value, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let team = &row.user_id;
    check_member(&mut tx, team, edit.member, false, true).await?;
    if let Some(receipt) =
        read_receipt(&mut tx, team, edit.member, edit.scope, edit.operation_id).await?
    {
        if receipt["payloadHash"] != edit.hash || receipt["operation"] != edit.operation {
            return Err(changed());
        }
        return Ok(receipt);
    }
    if edit.scope != "storyboard" {
        let valid:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM team_ai_turns WHERE id=? AND team_id=? AND member_id=? AND canvas_id=?
             AND state='open' AND permission='edit')"
        ).bind(edit.scope).bind(team).bind(edit.member).bind(&row.id).fetch_one(&mut *tx).await?;
        if !valid {
            return Err(changed());
        }
        if edit.operation == "canvas.node.delete" {
            let key = edit.result["deletedNodeIds"][0]
                .as_str()
                .ok_or_else(changed)?;
            let active:bool=sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM dxtv_team_generation_charges c LEFT JOIN tasks t
                 ON t.user_id=c.team_id AND t.id=c.task_id WHERE c.team_id=? AND c.canvas_id=? AND c.node_id=?
                  AND (c.status='reserved' OR t.status IN ('queued','running','held')))"
            ).bind(team).bind(&row.id).bind(key).fetch_one(&mut *tx).await?;
            if active {
                return Err(DbError::Conflict("该节点还有未完成的生成任务".into()));
            }
        }
    }
    let revision = row.revision;
    let updated = repo_team_canvas::save_canvas_tx(&mut tx, row, None, false).await?;
    sqlx::query(
        "INSERT INTO team_ai_receipts(team_id,member_id,canvas_id,scope,operation_id,operation,payload_hash,expected_revision,result_json,created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?)"
    ).bind(&updated.user_id).bind(edit.member).bind(&updated.id).bind(edit.scope).bind(edit.operation_id)
     .bind(edit.operation).bind(edit.hash).bind(revision).bind(edit.result.to_string()).bind(Utc::now().to_rfc3339())
     .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(
        json!({"operation":edit.operation,"operationId":edit.operation_id,"payloadHash":edit.hash,
        "expectedRevision":revision,"result":edit.result,"replayed":false}),
    )
}
