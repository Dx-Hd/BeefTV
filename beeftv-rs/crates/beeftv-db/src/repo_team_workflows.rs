//! 团队运行日志与转写报价。工作流进度和被修改的节点同一事务提交。

use crate::{DbError, models::CanvasProjectRow, repo_team_canvas};
use chrono::Utc;
use sqlx::{FromRow, SqlitePool};
mod legacy;

pub fn intent(template: &str, canvas: &str, instance: &str, source: i64, version: i64) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(
        serde_json::json!([template, canvas, instance, source, version]).to_string(),
    ))
}

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    crate::repo::workflow_recipes::ensure(pool).await?;
    crate::repo::workflow_pages::ensure(pool).await?;
    for sql in [
        "CREATE TABLE IF NOT EXISTS team_workflow_journal (
            id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,operation_id TEXT NOT NULL,
            request_hash TEXT NOT NULL,canvas_id TEXT NOT NULL,instance_id TEXT NOT NULL,template_id TEXT NOT NULL,
            status TEXT NOT NULL,version INTEGER NOT NULL,state_json TEXT NOT NULL,
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            UNIQUE(team_id,member_id,operation_id))",
        "CREATE UNIQUE INDEX IF NOT EXISTS team_workflow_one_active ON team_workflow_journal
            (team_id,canvas_id,instance_id) WHERE status IN ('waiting_confirmation','waiting_next','checking','running')",
        "CREATE INDEX IF NOT EXISTS team_workflow_instance ON team_workflow_journal
            (team_id,canvas_id,instance_id,created_at)",
        "CREATE UNIQUE INDEX IF NOT EXISTS team_speech_active ON tasks
            (user_id,project_id,json_extract(input_json,'$.speech.memberId'),json_extract(input_json,'$.speech.nodeId'))
            WHERE type IN ('team_transcription','team_local_transcription') AND status IN ('queued','running') AND json_valid(input_json)",
        "CREATE TABLE IF NOT EXISTS team_speech_quotes (
            id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,operation_id TEXT NOT NULL,
            request_hash TEXT NOT NULL,payload_json TEXT NOT NULL,expires_at TEXT NOT NULL,
            UNIQUE(team_id,member_id,operation_id))",
    ]{sqlx::query(sql).execute(pool).await?;}
    legacy::import(pool).await
}

#[derive(Clone, FromRow)]
pub struct Run {
    pub id: String,
    pub team_id: String,
    pub member_id: String,
    pub operation_id: String,
    pub request_hash: String,
    pub canvas_id: String,
    pub instance_id: String,
    pub template_id: String,
    pub status: String,
    pub version: i64,
    pub state_json: String,
}

pub async fn run(pool: &SqlitePool, team: &str, id: &str) -> Result<Run, DbError> {
    sqlx::query_as("SELECT * FROM team_workflow_journal WHERE team_id=? AND id=?")
        .bind(team)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound("团队运行记录不存在".into()))
}

pub async fn latest(
    pool: &SqlitePool,
    team: &str,
    canvas: &str,
    instance: &str,
) -> Result<Option<Run>, DbError> {
    Ok(sqlx::query_as(
        "SELECT * FROM team_workflow_journal WHERE team_id=? AND canvas_id=? AND instance_id=?
        ORDER BY CASE WHEN status IN ('waiting_confirmation','waiting_next','checking','running') THEN 0 ELSE 1 END,
          created_at DESC,rowid DESC LIMIT 1",
    )
    .bind(team)
    .bind(canvas)
    .bind(instance)
    .fetch_optional(pool)
    .await?)
}

pub async fn history(pool: &SqlitePool, team: &str, template: &str) -> Result<Vec<Run>, DbError> {
    Ok(sqlx::query_as(
        "SELECT * FROM team_workflow_journal WHERE team_id=? AND template_id=?
        ORDER BY created_at DESC,rowid DESC LIMIT 100",
    )
    .bind(team)
    .bind(template)
    .fetch_all(pool)
    .await?)
}

pub async fn by_operation(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    operation: &str,
) -> Result<Option<Run>, DbError> {
    Ok(sqlx::query_as(
        "SELECT * FROM team_workflow_journal WHERE team_id=? AND member_id=? AND operation_id=?",
    )
    .bind(team)
    .bind(member)
    .bind(operation)
    .fetch_optional(pool)
    .await?)
}

/// version 为 0 表示新建。冲突时不写入画布或快照，由调用方回读操作回执。
pub async fn save(
    pool: &SqlitePool,
    row: &Run,
    canvas: Option<&CanvasProjectRow>,
) -> Result<bool, DbError> {
    if row.version < 0 {
        return Err(DbError::Conflict("历史运行仅能查询".into()));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = Utc::now().to_rfc3339();
    let changed = if row.version == 0 {
        sqlx::query("INSERT INTO team_workflow_journal
            (id,team_id,member_id,operation_id,request_hash,canvas_id,instance_id,template_id,status,version,state_json,created_at,updated_at)
            SELECT ?,?,?,?,?,?,?,?,?,1,?,?,? WHERE EXISTS(SELECT 1 FROM canvas_workflows WHERE user_id=? AND id=?)
            ON CONFLICT DO NOTHING")
            .bind(&row.id).bind(&row.team_id).bind(&row.member_id).bind(&row.operation_id).bind(&row.request_hash)
            .bind(&row.canvas_id).bind(&row.instance_id).bind(&row.template_id).bind(&row.status)
            .bind(&row.state_json).bind(&now).bind(&now).bind(&row.team_id).bind(&row.template_id).execute(&mut *tx).await?
    } else {
        sqlx::query(
            "UPDATE team_workflow_journal SET status=?,version=version+1,state_json=?,updated_at=?
            WHERE id=? AND team_id=? AND member_id=? AND version=?",
        )
        .bind(&row.status)
        .bind(&row.state_json)
        .bind(&now)
        .bind(&row.id)
        .bind(&row.team_id)
        .bind(&row.member_id)
        .bind(row.version)
        .execute(&mut *tx)
        .await
        .map_err(|err| repo_team_canvas::unique_conflict(err.into(), "该实例已有未完成的运行"))?
    };
    if changed.rows_affected() != 1 {
        tx.rollback().await?;
        return Ok(false);
    }
    if let Some(canvas) = canvas {
        if canvas.user_id != row.team_id || canvas.id != row.canvas_id {
            return Err(DbError::Conflict("运行和目标画布不匹配".into()));
        }
        repo_team_canvas::save_canvas_tx(&mut tx, canvas.clone(), None, false).await?;
    }
    tx.commit().await?;
    Ok(true)
}

#[derive(FromRow)]
pub struct Quote {
    pub id: String,
    pub request_hash: String,
    pub payload_json: String,
    pub expires_at: String,
}

/// 保持步骤受理、预留、任务和节点绑定原子。受理前取消或版本不符会使整笔预留回滚。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn accept_step(
    db: &mut sqlx::SqliteConnection,
    team: &str,
    member: &str,
    operation: &str,
    canvas: &str,
    node: &str,
    task: &str,
    charge: &str,
) -> Result<(), DbError> {
    let now = Utc::now().to_rfc3339();
    let updated=sqlx::query(
        "UPDATE team_workflow_journal AS w SET status='running',version=w.version+1,updated_at=?1,
         state_json=json_set(w.state_json,
          '$.confirmation',json_object('canvasRevision',c.canvas_revision,'configRevision',c.config_revision,
             'rateRevision',c.rate_revision,'points',c.points),
          '$.view.updatedAt',?1,'$.view.status','running','$.view.taskId',c.task_id,'$.view.chargeId',c.id,
          '$.view.points',c.points,
          '$.view.steps['||json_extract(w.state_json,'$.cursor')||'].taskId',c.task_id,
          '$.view.steps['||json_extract(w.state_json,'$.cursor')||'].status','running')
         FROM dxtv_team_generation_charges AS c
         WHERE c.team_id=?2 AND c.member_id=?3 AND c.operation_id=?4 AND c.canvas_id=?5 AND c.node_id=?6
          AND c.task_id=?7 AND c.id=?8 AND c.kind='image' AND c.status='reserved'
          AND w.team_id=c.team_id AND w.member_id=c.member_id AND w.canvas_id=c.canvas_id
          AND w.status='waiting_confirmation' AND json_extract(w.state_json,'$.operation')=c.operation_id
          AND json_extract(w.state_json,'$.view.canvasNodeId')=c.node_id
          AND json_extract(w.state_json,'$.view.canvasRevision')=c.canvas_revision"
    ).bind(now).bind(team).bind(member).bind(operation).bind(canvas).bind(node).bind(task).bind(charge).execute(db).await?;
    if updated.rows_affected() != 1 {
        return Err(DbError::Conflict("工作流步骤已变更，未扣除积分".into()));
    }
    Ok(())
}

pub async fn quote(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    operation: &str,
) -> Result<Option<Quote>, DbError> {
    Ok(sqlx::query_as(
        "SELECT * FROM team_speech_quotes WHERE team_id=? AND member_id=? AND operation_id=?",
    )
    .bind(team)
    .bind(member)
    .bind(operation)
    .fetch_optional(pool)
    .await?)
}

pub async fn add_quote(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    operation: &str,
    q: &Quote,
) -> Result<Quote, DbError> {
    sqlx::query("INSERT INTO team_speech_quotes(id,team_id,member_id,operation_id,request_hash,payload_json,expires_at)
        VALUES(?,?,?,?,?,?,?) ON CONFLICT(team_id,member_id,operation_id) DO NOTHING")
        .bind(&q.id).bind(team).bind(member).bind(operation).bind(&q.request_hash).bind(&q.payload_json)
        .bind(&q.expires_at).execute(pool).await?;
    quote(pool, team, member, operation)
        .await?
        .ok_or_else(|| DbError::Conflict("转写报价已变化".into()))
}

pub async fn speech_task(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    canvas: &str,
    operation: &str,
    cloud: bool,
) -> Result<Option<String>, DbError> {
    let kind = if cloud {
        "team_transcription"
    } else {
        "team_local_transcription"
    };
    Ok(sqlx::query_scalar(
        "SELECT id FROM tasks WHERE user_id=? AND project_id=? AND type=?
            AND json_valid(input_json) AND json_extract(input_json,'$.speech.memberId')=?
            AND json_extract(input_json,'$.speech.operationId')=? LIMIT 1",
    )
    .bind(team)
    .bind(canvas)
    .bind(kind)
    .bind(member)
    .bind(operation)
    .fetch_optional(pool)
    .await?)
}

pub async fn pending_speech(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    canvas: &str,
    node: &str,
) -> Result<Option<(String, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT input_json,status FROM tasks t WHERE user_id=? AND project_id=?
        AND type IN ('team_transcription','team_local_transcription')
        AND (status IN ('queued','running') OR (type='team_transcription' AND status IN ('failed','cancelled')
          AND EXISTS (SELECT 1 FROM dxtv_team_generation_charges c
          WHERE c.task_id=t.id AND c.team_id=t.user_id AND c.kind='transcription' AND c.status='reserved')))
        AND json_valid(input_json) AND json_extract(input_json,'$.speech.memberId')=?
        AND json_extract(input_json,'$.speech.nodeId')=? LIMIT 1",
    )
    .bind(team)
    .bind(canvas)
    .bind(member)
    .bind(node)
    .fetch_optional(pool)
    .await?)
}
