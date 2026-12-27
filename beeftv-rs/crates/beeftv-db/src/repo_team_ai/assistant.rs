//! 团队对话使用团队、成员、画布三重范围。每次报价持久化一次，确认与取消均使用条件更新。
pub mod legacy;
use super::{changed, check_member};
use crate::{DbError, models::TeamMemberRow};
use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

#[derive(Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub turn_id: String,
    pub canvas_id: String,
    pub permission: String,
    pub state: String,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(skip)]
    pub session_id: String,
}
type Result<T> = std::result::Result<T, DbError>;

pub async fn new_turn(
    pool: &SqlitePool,
    m: &TeamMemberRow,
    canvas: &str,
    permission: &str,
) -> Result<String> {
    let id = format!(
        "{}{}",
        Uuid::new_v4().simple(),
        &Uuid::new_v4().simple().to_string()[..16]
    );
    let now = Utc::now().to_rfc3339();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_member(&mut tx, &m.team_id, &m.id, false, permission == "edit").await?;
    let wrote = sqlx::query(
        "INSERT INTO team_ai_turns(id,team_id,member_id,canvas_id,permission,created_at,updated_at)
         SELECT ?,user_id,?,id,?,?,? FROM canvas_projects WHERE id=? AND user_id=?",
    )
    .bind(&id)
    .bind(&m.id)
    .bind(permission)
    .bind(&now)
    .bind(&now)
    .bind(canvas)
    .bind(&m.team_id)
    .execute(&mut *tx)
    .await?;
    if wrote.rows_affected() != 1 {
        return Err(changed());
    }
    tx.commit().await?;
    Ok(id)
}

pub async fn turn(pool: &SqlitePool, m: &TeamMemberRow, id: &str) -> Result<Turn> {
    let row = sqlx::query_as(
        "SELECT t.id AS turn_id,t.canvas_id,t.permission,t.state,t.session_id FROM team_ai_turns t
         JOIN canvas_projects c ON c.id=t.canvas_id AND c.user_id=t.team_id
         WHERE t.id=? AND t.team_id=? AND t.member_id=?",
    )
    .bind(id)
    .bind(&m.team_id)
    .bind(&m.id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(t) => Ok(t),
        None => legacy::turn(pool, m, id).await,
    }
}

pub async fn bind(pool: &SqlitePool, m: &TeamMemberRow, t: &Turn, sid: &str) -> Result<()> {
    if t.read_only || legacy::is_legacy_session(sid) {
        return Err(legacy::read_only());
    }
    let changed_rows=sqlx::query(
        "UPDATE team_ai_turns SET session_id=?,updated_at=? WHERE id=? AND team_id=? AND member_id=? AND state='open'
          AND (session_id='' OR session_id=?) AND EXISTS(SELECT 1 FROM team_ai_sessions s
          WHERE s.team_id=team_ai_turns.team_id AND s.member_id=team_ai_turns.member_id
          AND s.canvas_id=team_ai_turns.canvas_id AND s.id=?)"
    ).bind(sid).bind(Utc::now().to_rfc3339()).bind(&t.turn_id).bind(&m.team_id).bind(&m.id).bind(sid).bind(sid).execute(pool).await?;
    if changed_rows.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}

pub async fn end(pool: &SqlitePool, m: &TeamMemberRow, turn: &str) -> Result<()> {
    let result=sqlx::query(
        "UPDATE team_ai_turns SET state='closed',updated_at=? WHERE id=? AND team_id=? AND member_id=?
         AND NOT EXISTS(SELECT 1 FROM team_ai_calls WHERE turn_id=? AND (state IN ('submitting','reserved','running')
          OR (request_id<>'' AND state IN ('quoted','confirmed','tools') AND team_ai_turns.state='open')))"
    ).bind(Utc::now().to_rfc3339()).bind(turn).bind(&m.team_id).bind(&m.id).bind(turn).execute(pool).await?;
    if result.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}

pub async fn sessions(pool: &SqlitePool, m: &TeamMemberRow, canvas: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let rows:Vec<(String,String,String,bool,i64)>=sqlx::query_as(
        "SELECT s.id,s.title,s.updated_at,s.active,(SELECT COUNT(DISTINCT turn_id) FROM team_ai_calls c
            WHERE c.session_id=s.id AND c.request_id<>'')
         FROM team_ai_sessions s WHERE s.team_id=? AND s.member_id=? AND s.canvas_id=? ORDER BY s.updated_at DESC"
    ).bind(&m.team_id).bind(&m.id).bind(canvas).fetch_all(&mut *tx).await?;
    let old = legacy::listed(&mut tx, m, canvas).await?;
    tx.commit().await?;
    let current = rows.iter().find(|r| r.3).map(|r| r.0.clone());
    let mut items:Vec<_>=rows.into_iter().filter(|r|!legacy::is_legacy_session(&r.0)).map(|(id,title,updated,_,count)|
        json!({"sessionId":id,"title":title,"updatedAt":updated,"turnCount":count})).collect();
    items.extend(old);
    items.sort_by(|a, b| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
    let current = current.filter(|id| items.iter().any(|v| v["sessionId"].as_str() == Some(id)));
    Ok(json!({"sessions":items,"currentSessionId":current}))
}

pub enum SessionChange<'a> {
    Create,
    Activate(&'a str),
    Delete(&'a str),
}

pub async fn session_change(
    pool: &SqlitePool,
    m: &TeamMemberRow,
    canvas: &str,
    op: SessionChange<'_>,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_member(&mut tx, &m.team_id, &m.id, false, false).await?;
    let now = Utc::now().to_rfc3339();
    let id = match op {
        SessionChange::Create => Uuid::new_v4().to_string(),
        SessionChange::Activate(id) | SessionChange::Delete(id) => {
            if legacy::is_legacy_session(id) {
                if matches!(op, SessionChange::Delete(_)) {
                    return Err(legacy::read_only());
                }
                legacy::select(&mut tx, m, canvas, id).await?;
            }
            let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_ai_sessions WHERE id=? AND team_id=? AND member_id=? AND canvas_id=?)")
                .bind(id).bind(&m.team_id).bind(&m.id).bind(canvas).fetch_one(&mut *tx).await?;
            if !allowed {
                return Err(DbError::NotFound("未找到当前画布对话".into()));
            }
            id.to_owned()
        }
    };
    if matches!(op, SessionChange::Delete(_)) {
        let live:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM team_ai_calls c JOIN team_ai_turns t ON t.id=c.turn_id
            WHERE c.session_id=? AND t.state='open' AND c.state IN ('quoted','confirmed','reserved','running','submitting','tools'))"
        ).bind(&id).fetch_one(&mut *tx).await?;
        if live {
            return Err(DbError::Conflict("请先结束当前制作或对话".into()));
        }
        sqlx::query("DELETE FROM team_ai_sessions WHERE id=?")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE team_ai_turns SET state='closed' WHERE session_id=?")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        // 保留对账键和回执，删除已结束会话的正文。
        sqlx::query(
            "UPDATE team_ai_calls SET request_json='{}',result_json='{}' WHERE session_id=?",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        let current:Option<String>=sqlx::query_scalar(
            "SELECT id FROM team_ai_sessions WHERE team_id=? AND member_id=? AND canvas_id=? ORDER BY active DESC,updated_at DESC LIMIT 1"
        ).bind(&m.team_id).bind(&m.id).bind(canvas).fetch_optional(&mut *tx).await?;
        if let Some(active) = &current {
            sqlx::query("UPDATE team_ai_sessions SET active=1 WHERE id=?")
                .bind(active)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        return Ok(json!({"sessionId":id,"deleted":true,"currentSessionId":current}));
    }
    sqlx::query("UPDATE team_ai_sessions SET active=0 WHERE team_id=? AND member_id=? AND canvas_id=? AND active=1")
        .bind(&m.team_id).bind(&m.id).bind(canvas).execute(&mut *tx).await?;
    if matches!(op, SessionChange::Create) {
        sqlx::query("INSERT INTO team_ai_sessions(id,team_id,member_id,canvas_id,created_at,updated_at) VALUES(?,?,?,?,?,?)")
            .bind(&id).bind(&m.team_id).bind(&m.id).bind(canvas).bind(&now).bind(&now).execute(&mut *tx).await?;
    } else {
        sqlx::query("UPDATE team_ai_sessions SET active=1,updated_at=? WHERE id=?")
            .bind(&now)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(json!({"sessionId":id}))
}

#[derive(Clone, sqlx::FromRow)]
pub struct Call {
    pub turn_id: String,
    pub call_id: String,
    pub session_id: String,
    pub request_id: String,
    pub hash: String,
    pub request_json: String,
    pub quote_json: String,
    pub state: String,
    pub task_id: String,
    pub result_json: String,
    pub created_at: String,
}

impl Call {
    pub fn quote(&self) -> Result<Value> {
        serde_json::from_str(&self.quote_json).map_err(|_| changed())
    }
    pub fn input(&self) -> Result<Value> {
        serde_json::from_str(&self.request_json).map_err(|_| changed())
    }
    pub fn result(&self) -> Result<Value> {
        serde_json::from_str(&self.result_json).map_err(|_| changed())
    }
    pub fn terminal(&self) -> bool {
        matches!(
            self.state.as_str(),
            "completed" | "failed" | "cancelled" | "rejected"
        )
    }
}

pub async fn calls(
    pool: &SqlitePool,
    m: &TeamMemberRow,
    canvas: &str,
    turn: Option<&str>,
    session: Option<&str>,
) -> Result<Vec<Call>> {
    if turn.is_none() && session.is_none() {
        return Err(changed());
    }
    Ok(sqlx::query_as(
        "SELECT c.* FROM team_ai_calls c JOIN team_ai_turns t ON c.turn_id=t.id
         WHERE t.team_id=? AND t.member_id=? AND t.canvas_id=? AND (? IS NULL OR c.turn_id=?)
         AND (? IS NULL OR (c.session_id=? AND c.request_id<>'')) ORDER BY c.rowid",
    )
    .bind(&m.team_id)
    .bind(&m.id)
    .bind(canvas)
    .bind(turn)
    .bind(turn)
    .bind(session)
    .bind(session)
    .fetch_all(pool)
    .await?)
}

pub async fn record(pool: &SqlitePool, m: &TeamMemberRow, t: &Turn, call: &Call) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_member(&mut tx, &m.team_id, &m.id, false, true).await?;
    let valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_ai_turns WHERE id=? AND member_id=? AND team_id=? AND canvas_id=? AND state='open' AND session_id=?)"
    ).bind(&t.turn_id).bind(&m.id).bind(&m.team_id).bind(&t.canvas_id).bind(&call.session_id).fetch_one(&mut *tx).await?;
    if !valid || t.turn_id != call.turn_id {
        return Err(changed());
    }
    let mixed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_ai_calls WHERE turn_id=? AND request_id<>?)",
    )
    .bind(&t.turn_id)
    .bind(&call.request_id)
    .fetch_one(&mut *tx)
    .await?;
    if mixed {
        return Err(changed());
    }
    let previous: Option<String> =
        sqlx::query_scalar("SELECT hash FROM team_ai_calls WHERE turn_id=? AND call_id=?")
            .bind(&t.turn_id)
            .bind(&call.call_id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(hash) = previous {
        if hash == call.hash {
            return Ok(false);
        }
        return Err(changed());
    }
    if !call.request_id.is_empty() {
        let busy:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM team_ai_calls c JOIN team_ai_turns t ON t.id=c.turn_id
             WHERE c.session_id=? AND c.request_id<>'' AND c.turn_id<>?
             AND (c.request_id=? OR (t.state='open' AND c.state IN ('quoted','confirmed','reserved','running','submitting','tools'))))"
        ).bind(&call.session_id).bind(&t.turn_id).bind(&call.request_id).fetch_one(&mut *tx).await?;
        if busy {
            return Err(DbError::Conflict("当前对话已有待确认或已提交的请求".into()));
        }
        let request = call.input()?;
        let title: String = request["message"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(48)
            .collect();
        sqlx::query("UPDATE team_ai_sessions SET updated_at=?,title=CASE WHEN title='' THEN ? ELSE title END WHERE id=?")
            .bind(&call.created_at).bind(title).bind(&call.session_id).execute(&mut *tx).await?;
    }
    sqlx::query(
        "INSERT INTO team_ai_calls(turn_id,call_id,session_id,request_id,hash,request_json,quote_json,state,created_at,updated_at)
        VALUES (?,?,?,?,?,?,?,'quoted',?,?)"
    ).bind(&call.turn_id).bind(&call.call_id).bind(&call.session_id).bind(&call.request_id)
      .bind(&call.hash).bind(&call.request_json).bind(&call.quote_json).bind(&call.created_at).bind(&call.created_at).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn advance(
    pool: &SqlitePool,
    m: &TeamMemberRow,
    call: &Call,
    state: &str,
    task_id: &str,
    result: &Value,
) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_member(&mut tx, &m.team_id, &m.id, false, true).await?;
    let rows=sqlx::query(
        "UPDATE team_ai_calls SET state=?,task_id=?,result_json=?,updated_at=? WHERE turn_id=? AND call_id=? AND state=? AND hash=?
        AND EXISTS(SELECT 1 FROM team_ai_turns t WHERE t.id=turn_id AND t.team_id=? AND t.member_id=? AND t.state='open')"
    ).bind(state).bind(task_id).bind(result.to_string()).bind(Utc::now().to_rfc3339()).bind(&call.turn_id).bind(&call.call_id)
        .bind(&call.state).bind(&call.hash).bind(&m.team_id).bind(&m.id).execute(&mut *tx).await?;
    if rows.rows_affected() != 1 {
        return Err(changed());
    }
    if !call.request_id.is_empty()
        && matches!(state, "completed" | "failed" | "rejected" | "cancelled")
    {
        sqlx::query("UPDATE team_ai_turns SET state='closed',updated_at=? WHERE id=?")
            .bind(Utc::now().to_rfc3339())
            .bind(&call.turn_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
