//! One business turn per request. The public turn id is also the id of its first user message.
use crate::{DbError, models::AgentMessageRow, repo_agent};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

pub mod continuations;
pub mod orders;

type Result<T> = std::result::Result<T, DbError>;
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn missing() -> DbError {
    DbError::NotFound("助手轮次不存在或已失效".into())
}
fn changed() -> DbError {
    DbError::Conflict("轮次或会话已更新，请刷新后重试".into())
}

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for ddl in [
        "CREATE TABLE IF NOT EXISTS rs_assistant_turns(
          id TEXT PRIMARY KEY, user_id TEXT NOT NULL, canvas_id TEXT NOT NULL, session_id TEXT NOT NULL,
          request_id TEXT NOT NULL, input_hash TEXT NOT NULL, permission_mode TEXT NOT NULL, status TEXT NOT NULL,
          seq INTEGER NOT NULL, input_json TEXT NOT NULL, output_json TEXT NOT NULL DEFAULT '{}',
          intent_revoked INTEGER NOT NULL DEFAULT 0,
          steer_seq INTEGER NOT NULL DEFAULT 0, scope_rev INTEGER NOT NULL, continuation_id TEXT NOT NULL DEFAULT '',
          created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(user_id,canvas_id,request_id))",
        "CREATE UNIQUE INDEX IF NOT EXISTS rs_one_active_turn ON rs_assistant_turns(user_id,session_id) WHERE status IN ('running','finalizing')",
        "CREATE INDEX IF NOT EXISTS rs_turn_history ON rs_assistant_turns(user_id,session_id,seq)",
        "CREATE TABLE IF NOT EXISTS rs_assistant_native_sources (
          user_id TEXT NOT NULL, session_id TEXT NOT NULL, turn_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
          PRIMARY KEY(user_id,session_id,turn_id,fingerprint))",
        "CREATE TABLE IF NOT EXISTS rs_assistant_context (
          user_id TEXT NOT NULL,session_id TEXT NOT NULL,canvas_id TEXT NOT NULL,scope_rev INTEGER NOT NULL DEFAULT 1,
          after_seq INTEGER NOT NULL DEFAULT 0,plan_json TEXT NOT NULL DEFAULT 'null', PRIMARY KEY(user_id,session_id))",
    ]{sqlx::query(ddl).execute(&mut *tx).await?;}
    continuations::schema(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct Turn {
    pub id: String,
    pub user_id: String,
    pub canvas_id: String,
    pub session_id: String,
    pub request_id: String,
    pub input_hash: String,
    pub permission_mode: String,
    pub status: String,
    pub seq: i64,
    pub input_json: String,
    pub output_json: String,
    pub steer_seq: i64,
    pub intent_revoked: bool,
    pub scope_rev: i64,
    pub continuation_id: String,
    pub created_at: String,
    pub updated_at: String,
}
impl Turn {
    pub fn input(&self) -> Result<Value> {
        parse(&self.input_json)
    }
    pub fn output(&self) -> Result<Value> {
        parse(&self.output_json)
    }
    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "running" | "finalizing")
    }
}
fn parse(s: &str) -> Result<Value> {
    serde_json::from_str(s).map_err(|_| DbError::Invalid("助手记录无法解析".into()))
}

pub async fn get(pool: &SqlitePool, user: &str, id: &str) -> Result<Turn> {
    sqlx::query_as("SELECT * FROM rs_assistant_turns WHERE user_id=? AND id=?")
        .bind(user)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(missing)
}

pub async fn by_request(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    request: &str,
) -> Result<Option<Turn>> {
    Ok(sqlx::query_as(
        "SELECT * FROM rs_assistant_turns WHERE user_id=? AND canvas_id=? AND request_id=?",
    )
    .bind(user)
    .bind(canvas)
    .bind(request)
    .fetch_optional(pool)
    .await?)
}

pub async fn list(pool: &SqlitePool, user: &str, session: &str) -> Result<Vec<Turn>> {
    Ok(sqlx::query_as(
        "SELECT * FROM rs_assistant_turns WHERE user_id=? AND session_id=? ORDER BY seq",
    )
    .bind(user)
    .bind(session)
    .fetch_all(pool)
    .await?)
}

pub async fn active(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    session: &str,
) -> Result<Option<Turn>> {
    Ok(sqlx::query_as("SELECT * FROM rs_assistant_turns WHERE user_id=? AND canvas_id=? AND session_id=? AND status IN ('running','finalizing')")
        .bind(user).bind(canvas).bind(session).fetch_optional(pool).await?)
}

pub struct Admission<'a> {
    pub host_turn: Option<&'a str>,
    pub user: &'a str,
    pub canvas: &'a str,
    pub session: &'a str,
    pub request: &'a str,
    pub hash: &'a str,
    pub permission: &'a str,
    pub body: &'a Value,
    pub continuation: &'a str,
}
pub async fn begin(pool: &SqlitePool, a: Admission<'_>) -> Result<(Turn, bool)> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(prior) = sqlx::query_as::<_, Turn>(
        "SELECT * FROM rs_assistant_turns WHERE user_id=? AND canvas_id=? AND request_id=?",
    )
    .bind(a.user)
    .bind(a.canvas)
    .bind(a.request)
    .fetch_optional(&mut *tx)
    .await?
    {
        if prior.session_id != a.session
            || prior.input_hash != a.hash
            || prior.continuation_id != a.continuation
        {
            return Err(changed());
        }
        return Ok((prior, false));
    }
    let scope:Option<(i64,i64)>=sqlx::query_as("SELECT spent_budget_cents,max_budget_cents FROM agent_sessions WHERE user_id=? AND id=? AND canvas_project_id=? AND status='active' AND EXISTS(SELECT 1 FROM canvas_projects WHERE id=? AND user_id=?)")
        .bind(a.user).bind(a.session).bind(a.canvas).bind(a.canvas).bind(a.user).fetch_optional(&mut *tx).await?;
    let (spent, budget) = scope.ok_or_else(missing)?;
    if spent >= budget {
        return Err(DbError::Forbidden("本会话已达到预算上限".into()));
    }
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_turns WHERE user_id=? AND session_id=? AND status IN ('running','finalizing'))")
        .bind(a.user).bind(a.session).fetch_one(&mut *tx).await?;
    if busy {
        return Err(DbError::Conflict("该会话正在运行，可使用补充指令".into()));
    }
    sqlx::query(
        "INSERT OR IGNORE INTO rs_assistant_context (user_id,session_id,canvas_id) VALUES(?,?,?)",
    )
    .bind(a.user)
    .bind(a.session)
    .bind(a.canvas)
    .execute(&mut *tx)
    .await?;
    let rev:i64=sqlx::query_scalar("SELECT scope_rev FROM rs_assistant_context WHERE user_id=? AND session_id=? AND canvas_id=?")
        .bind(a.user).bind(a.session).bind(a.canvas).fetch_optional(&mut *tx).await?.ok_or_else(changed)?;
    if a.body["userIntent"] == true {
        continuations::invalidate_in(&mut tx, a.user, a.canvas, a.session).await?;
    }
    let content = a.body["message"].as_str().unwrap_or_default().to_owned();
    let msg = repo_agent::append_in(&mut tx, a.user, a.session, "user", content, 0, a.host_turn)
        .await?
        .ok_or_else(missing)?;
    if !a.continuation.is_empty() {
        continuations::bind(&mut tx, &a, &msg.id).await?;
    }
    let t=sqlx::query_as("INSERT INTO rs_assistant_turns (id,user_id,canvas_id,session_id,request_id,input_hash,permission_mode,status,seq,input_json,scope_rev,continuation_id,created_at,updated_at)
        VALUES(?,?,?,?,?,?,?,'running',?,?,?,?,?,?) RETURNING *")
        .bind(&msg.id).bind(a.user).bind(a.canvas).bind(a.session).bind(a.request).bind(a.hash).bind(a.permission)
        .bind(msg.seq).bind(a.body.to_string()).bind(rev).bind(a.continuation).bind(&msg.created_at).bind(&msg.created_at)
        .fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok((t, true))
}

pub async fn steer(pool: &SqlitePool, t: &Turn, input: Value) -> Result<()> {
    let result=sqlx::query("UPDATE rs_assistant_turns SET input_json=json_set(input_json,'$.supplementInputs',json_insert(COALESCE(json_extract(input_json,'$.supplementInputs'),'[]'),'$[#]',json(?))), steer_seq=steer_seq+1,updated_at=? WHERE id=? AND user_id=? AND status='running' AND steer_seq<24")
        .bind(input.to_string()).bind(now()).bind(&t.id).bind(&t.user_id).execute(pool).await?;
    if result.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}

// A concurrent steer either wins and joins this turn, or receives a real conflict.
pub async fn seal(pool: &SqlitePool, t: &Turn) -> Result<bool> {
    Ok(sqlx::query("UPDATE rs_assistant_turns SET status='finalizing',updated_at=? WHERE user_id=? AND id=? AND status='running' AND steer_seq=?")
        .bind(now()).bind(&t.user_id).bind(&t.id).bind(t.steer_seq).execute(pool).await?.rows_affected()==1)
}

pub async fn progress(pool: &SqlitePool, t: &Turn, data: &Value) -> Result<()> {
    let result=sqlx::query("UPDATE rs_assistant_turns SET output_json=?,updated_at=? WHERE user_id=? AND id=? AND status IN ('running','finalizing')")
        .bind(data.to_string()).bind(now()).bind(&t.user_id).bind(&t.id).execute(pool).await?;
    if result.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}
pub async fn finish(
    pool: &SqlitePool,
    t: &Turn,
    final_status: &str,
    data: &Value,
) -> Result<AgentMessageRow> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let n=sqlx::query("UPDATE rs_assistant_turns SET status=?,output_json=?,updated_at=? WHERE user_id=? AND id=? AND status IN ('running','finalizing')")
        .bind(final_status).bind(data.to_string()).bind(now()).bind(&t.user_id).bind(&t.id).execute(&mut *tx).await?;
    if n.rows_affected() != 1 {
        return Err(changed());
    }
    let reply = data["reply"].as_str().unwrap_or_default().to_owned();
    let row = repo_agent::append_in(
        &mut tx,
        &t.user_id,
        &t.session_id,
        "assistant",
        reply,
        0,
        None,
    )
    .await?
    .ok_or_else(missing)?;
    if !t.continuation_id.is_empty() {
        continuations::settle(&mut tx, t, final_status == "completed").await?;
    }
    if final_status != "completed" {
        orders::invalidate(&mut tx, &t.user_id, &t.id).await?;
    }
    tx.commit().await?;
    Ok(row)
}

pub async fn context(pool: &SqlitePool, user: &str, session: &str) -> Result<(i64, Value)> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT after_seq,plan_json FROM rs_assistant_context WHERE user_id=? AND session_id=?",
    )
    .bind(user)
    .bind(session)
    .fetch_optional(pool)
    .await?;
    if let Some((seq, plan)) = row {
        Ok((seq, parse(&plan)?))
    } else {
        Ok((0, Value::Null))
    }
}
pub async fn update_plan(pool: &SqlitePool, t: &Turn, plan: &Value) -> Result<()> {
    let n=sqlx::query("UPDATE rs_assistant_context SET plan_json=? WHERE user_id=? AND session_id=? AND scope_rev=? AND EXISTS(SELECT 1 FROM rs_assistant_turns WHERE id=? AND status='running')")
        .bind(plan.to_string()).bind(&t.user_id).bind(&t.session_id).bind(t.scope_rev).bind(&t.id).execute(pool).await?;
    if n.rows_affected() != 1 {
        return Err(changed());
    }
    Ok(())
}

pub async fn new_scope(pool: &SqlitePool, user: &str, canvas: &str, session: &str) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let seq:i64=sqlx::query_scalar("SELECT last_seq FROM agent_sessions WHERE user_id=? AND canvas_project_id=? AND id=? AND NOT EXISTS(SELECT 1 FROM rs_assistant_turns WHERE user_id=? AND session_id=? AND status IN ('running','finalizing'))")
        .bind(user).bind(canvas).bind(session).bind(user).bind(session).fetch_optional(&mut *tx).await?.ok_or_else(changed)?;
    sqlx::query("INSERT INTO rs_assistant_context(user_id,session_id,canvas_id,after_seq) VALUES(?,?,?,?) ON CONFLICT(user_id,session_id) DO UPDATE SET after_seq=excluded.after_seq,scope_rev=scope_rev+1,plan_json='null'")
        .bind(user).bind(session).bind(canvas).bind(seq).execute(&mut *tx).await?;
    orders::expire_session(&mut tx, user, session).await?;
    continuations::expire_session(&mut tx, user, session).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn purge_session(
    db: &mut SqliteConnection,
    user: &str,
    session: &str,
) -> Result<()> {
    let running:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_turns WHERE user_id=? AND session_id=? AND status IN ('running','finalizing'))")
        .bind(user).bind(session).fetch_one(&mut *db).await?;
    if running {
        return Err(changed());
    }
    continuations::expire_session(db, user, session).await?;
    orders::expire_session(db, user, session).await?;
    for table in [
        "rs_assistant_native_sources",
        "rs_assistant_context",
        "rs_assistant_turns",
    ] {
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE user_id=? AND session_id=?"
        ))
        .bind(user)
        .bind(session)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

pub async fn recover(pool: &SqlitePool, user: &str) -> Result<usize> {
    let rows: Vec<Turn> = sqlx::query_as(
        "SELECT * FROM rs_assistant_turns WHERE user_id=? AND status IN ('running','finalizing')",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    for t in &rows {
        let mut data = t.output()?;
        data["error"] = json!("服务重启中断了本轮，请检查已有结果后再继续");
        data["errorReason"] = json!("turn_interrupted");
        finish(pool, t, "interrupted", &data).await?;
    }
    continuations::recover(pool, user).await?;
    Ok(rows.len())
}

pub fn identity(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

pub async fn pin_source(pool: &SqlitePool, t: &Turn, hash: &str, record: bool) -> Result<bool> {
    if record {
        sqlx::query("INSERT OR IGNORE INTO rs_assistant_native_sources(user_id,session_id,turn_id,fingerprint) SELECT t.user_id,t.session_id,t.id,? FROM rs_assistant_turns t JOIN rs_assistant_context c ON c.user_id=t.user_id AND c.session_id=t.session_id AND c.scope_rev=t.scope_rev WHERE t.id=? AND t.user_id=? AND t.session_id=?")
            .bind(hash).bind(&t.id).bind(&t.user_id).bind(&t.session_id).execute(pool).await?;
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rs_assistant_native_sources WHERE user_id=? AND session_id=? AND turn_id=? AND fingerprint=?)")
        .bind(&t.user_id).bind(&t.session_id).bind(&t.id).bind(hash).fetch_one(pool).await?)
}
