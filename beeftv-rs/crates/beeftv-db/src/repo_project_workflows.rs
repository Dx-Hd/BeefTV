//! 章节制作工作流。项目审批、章节进度和画布生成任务的归属分开保存。
mod outputs;
pub(crate) use outputs::task_count;
mod production;
mod progress;

pub use outputs::{capture_task, register_output, validate_task};
pub use production::{ProductionError, context, register_canvas};
pub use progress::update_step;

use crate::{
    DbError,
    models::TaskRow,
    repo::TASK_SELECT,
    repo_project_context::{active, touch},
};
use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

type Result<T> = std::result::Result<T, DbError>;
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn invalid(message: &str) -> DbError {
    DbError::Invalid(message.into())
}
fn missing(message: &str) -> DbError {
    DbError::NotFound(message.into())
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}

const STEPS: [(&str, &str); 6] = [
    ("story", "剧情与章节"),
    ("assets", "资产拆分"),
    ("storyboard", "分镜脚本"),
    ("previz", "黑白动作预演"),
    ("video", "视频生成"),
    ("delivery", "交付与打包"),
];

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for sql in [
        "CREATE TABLE IF NOT EXISTS workflow_template_versions (
            id TEXT PRIMARY KEY,template_key TEXT NOT NULL,name TEXT NOT NULL,version INTEGER NOT NULL,
            definition_json TEXT NOT NULL,created_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_workflow_template_version ON workflow_template_versions(template_key,version)",
        "CREATE TABLE IF NOT EXISTS workflow_instances (
            id TEXT PRIMARY KEY,project_id TEXT NOT NULL,unit_id TEXT NOT NULL DEFAULT '',
            template_version_id TEXT NOT NULL,scope TEXT NOT NULL,status TEXT NOT NULL,revision INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_workflow_instance_scope ON workflow_instances(project_id,unit_id,template_version_id)",
        "CREATE TABLE IF NOT EXISTS workflow_step_instances (
            id TEXT PRIMARY KEY,workflow_instance_id TEXT NOT NULL,step_key TEXT NOT NULL,name TEXT NOT NULL,
            position INTEGER NOT NULL,status TEXT NOT NULL,input_json TEXT NOT NULL DEFAULT '{}',output_json TEXT NOT NULL DEFAULT '{}',
            error TEXT NOT NULL DEFAULT '',started_at TEXT,completed_at TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_workflow_steps_instance_key ON workflow_step_instances(workflow_instance_id,step_key)",
        "CREATE TABLE IF NOT EXISTS workflow_step_tasks(
            id TEXT PRIMARY KEY,workflow_step_id TEXT NOT NULL,task_id TEXT NOT NULL,created_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_workflow_step_tasks_unique ON workflow_step_tasks(workflow_step_id,task_id)",
        "CREATE INDEX IF NOT EXISTS idx_workflow_step_tasks_task ON workflow_step_tasks(task_id)",
        "CREATE TABLE IF NOT EXISTS production_task_links(
            id TEXT PRIMARY KEY,task_id TEXT NOT NULL,project_id TEXT NOT NULL,canvas_id TEXT NOT NULL DEFAULT '',
            unit_id TEXT NOT NULL DEFAULT '',shot_id TEXT NOT NULL DEFAULT '',workflow_step_id TEXT NOT NULL DEFAULT '',
            artifact_type TEXT NOT NULL DEFAULT '',created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_production_task_context ON production_task_links(task_id,shot_id,artifact_type)",
        "CREATE INDEX IF NOT EXISTS idx_production_tasks_project_unit ON production_task_links(project_id,unit_id,task_id)"
    ]{sqlx::query(sql).execute(&mut *tx).await?;}
    let steps: Vec<Value> = STEPS
        .iter()
        .map(|(k, n)| json!({"key":k,"name":n}))
        .collect();
    sqlx::query("INSERT INTO workflow_template_versions(id,template_key,name,version,definition_json,created_at)
        VALUES(?,'short-drama-production','短剧分镜工作流',2,?,?) ON CONFLICT(template_key,version) DO NOTHING")
        .bind(id()).bind(json!({"scope":["project","unit"],"steps":steps}).to_string()).bind(now()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    id: String,
    project_id: String,
    unit_id: String,
    template_version_id: String,
    scope: String,
    status: String,
    revision: i64,
    created_at: String,
    updated_at: String,
}
const INSTANCE: &str =
    "SELECT id,project_id,COALESCE(unit_id,'') unit_id,template_version_id,scope,status,revision,
    CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at FROM workflow_instances";

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    id: String,
    workflow_instance_id: String,
    step_key: String,
    name: String,
    position: i64,
    status: String,
    input_json: String,
    output_json: String,
    error: String,
    started_at: Option<String>,
    completed_at: Option<String>,
    created_at: String,
    updated_at: String,
    #[serde(skip)]
    unit_id: String,
}
const STEP:&str="SELECT s.id,s.workflow_instance_id,s.step_key,s.name,s.position,s.status,
    COALESCE(s.input_json,'{}') input_json,COALESCE(s.output_json,'{}') output_json,COALESCE(s.error,'') error,
    CAST(s.started_at AS TEXT) started_at,CAST(s.completed_at AS TEXT) completed_at,CAST(s.created_at AS TEXT) created_at,
    CAST(s.updated_at AS TEXT) updated_at,COALESCE(w.unit_id,'') unit_id FROM workflow_step_instances s
    JOIN workflow_instances w ON w.id=s.workflow_instance_id";

use crate::repo_project_context::require_unit;

async fn step(db: &mut SqliteConnection, project: &str, step_id: &str) -> Result<Step> {
    sqlx::query_as(&format!("{STEP} WHERE w.project_id=? AND s.id=?"))
        .bind(project)
        .bind(step_id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| missing("制作步骤不存在"))
}

async fn workflows(db: &mut SqliteConnection, project: &str, unit: Option<&str>) -> Result<Value> {
    let instances = sqlx::query_as::<_, Instance>(&format!(
        "{INSTANCE} WHERE project_id=?1 AND (?2 IS NULL OR unit_id=?2)
        ORDER BY created_at,id"
    ))
    .bind(project)
    .bind(unit)
    .fetch_all(&mut *db)
    .await?;
    let mut grouped: std::collections::HashMap<String, Vec<Step>> =
        std::collections::HashMap::new();
    for step in sqlx::query_as::<_, Step>(&format!(
        "{STEP} WHERE w.project_id=?1 AND (?2 IS NULL OR w.unit_id=?2)
        ORDER BY s.position,s.id"
    ))
    .bind(project)
    .bind(unit)
    .fetch_all(&mut *db)
    .await?
    {
        grouped
            .entry(step.workflow_instance_id.clone())
            .or_default()
            .push(step);
    }
    Ok(Value::Array(
        instances
            .into_iter()
            .map(|item| {
                let steps = grouped.remove(&item.id).unwrap_or_default();
                json!({"instance":item,"steps":steps})
            })
            .collect(),
    ))
}

async fn ensure(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: &str,
) -> Result<String> {
    active(db, user, project).await?;
    let scope = if unit.is_empty() {
        "project"
    } else {
        require_unit(db, project, unit).await?;
        "unit"
    };
    let template:String=sqlx::query_scalar("SELECT id FROM workflow_template_versions WHERE template_key='short-drama-production' AND version=2")
        .fetch_one(&mut *db).await?;
    if let Some(key)=sqlx::query_scalar("SELECT id FROM workflow_instances WHERE project_id=? AND COALESCE(unit_id,'')=? AND template_version_id=? AND scope=?")
        .bind(project).bind(unit).bind(&template).bind(scope).fetch_optional(&mut *db).await?{return Ok(key)}
    let stamp = now();
    let key = id();
    sqlx::query("INSERT INTO workflow_instances(id,project_id,unit_id,template_version_id,scope,status,revision,created_at,updated_at)
        VALUES (?,?,?,?,?,'active',1,?,?)").bind(&key).bind(project).bind(unit).bind(template).bind(scope).bind(&stamp).bind(&stamp).execute(&mut *db).await?;
    for (i, (step, name)) in STEPS.iter().enumerate() {
        sqlx::query("INSERT INTO workflow_step_instances(id,workflow_instance_id,step_key,name,position,status,input_json,output_json,error,created_at,updated_at)
            VALUES(?,?,?,?,?,?,'{}','{}','',?,?)").bind(id()).bind(&key).bind(*step).bind(*name).bind(i as i64)
            .bind(if i==0{"ready"}else{"pending"}).bind(&stamp).bind(&stamp).execute(&mut *db).await?;
    }
    if !unit.is_empty() {
        touch(db, user, project).await?;
    }
    Ok(key)
}

pub async fn seed(db: &mut SqliteConnection, user: &str, project: &str) -> Result<()> {
    ensure(db, user, project, "").await?;
    Ok(())
}

pub async fn create(pool: &SqlitePool, user: &str, project: &str, unit: &str) -> Result<Value> {
    if unit.trim().is_empty() {
        return Err(invalid("请选择制作章节"));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let key = ensure(&mut tx, user, project, unit).await?;
    let mut flows = workflows(&mut tx, project, Some(unit)).await?;
    let flow = flows
        .as_array_mut()
        .and_then(|a| a.iter_mut().find(|item| item["instance"]["id"] == key))
        .map(Value::take)
        .ok_or_else(|| missing("章节工作流不存在"))?;
    tx.commit().await?;
    Ok(flow)
}

pub async fn invalidate_unit(
    db: &mut SqliteConnection,
    project: &str,
    unit: &str,
    from_step: &str,
    updated_at: &str,
) -> Result<()> {
    let flows=sqlx::query_as::<_,(String,i64)>("SELECT w.id,s.position FROM workflow_instances w JOIN workflow_step_instances s
        ON w.id=s.workflow_instance_id WHERE w.project_id=? AND (w.scope='project' OR w.unit_id=?) AND s.step_key=?")
        .bind(project).bind(unit).bind(from_step).fetch_all(&mut *db).await?;
    for (instance, position) in flows {
        sqlx::query("UPDATE workflow_step_instances SET status=CASE WHEN position=? THEN 'running' ELSE 'pending' END,
            error='',completed_at=NULL,updated_at=? WHERE workflow_instance_id=? AND position>=?")
            .bind(position).bind(updated_at).bind(&instance).bind(position).execute(&mut *db).await?;
        sqlx::query("UPDATE workflow_instances SET status='active',revision=revision+1,updated_at=? WHERE id=? AND project_id=?")
            .bind(updated_at).bind(instance).bind(project).execute(&mut *db).await?;
    }
    Ok(())
}

pub async fn remove_in(db: &mut SqliteConnection, project: &str, unit: Option<&str>) -> Result<()> {
    for sql in [
        "DELETE FROM production_task_links WHERE project_id=?1 AND (?2 IS NULL OR unit_id=?2)",
        "DELETE FROM workflow_step_tasks WHERE workflow_step_id IN (SELECT s.id FROM workflow_step_instances s JOIN
           workflow_instances w ON w.id=s.workflow_instance_id WHERE w.project_id=?1 AND (?2 IS NULL OR w.unit_id=?2))",
        "DELETE FROM workflow_step_instances WHERE workflow_instance_id IN
           (SELECT id FROM workflow_instances WHERE project_id=?1 AND (?2 IS NULL OR unit_id=?2))",
        "DELETE FROM workflow_instances WHERE project_id=?1 AND (?2 IS NULL OR unit_id=?2)",
    ]{sqlx::query(sql).bind(project).bind(unit).execute(&mut *db).await?;}
    Ok(())
}

pub async fn read_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: Option<&str>,
) -> Result<(Value, Vec<TaskRow>)> {
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=? AND user_id=?)")
            .bind(project)
            .bind(user)
            .fetch_one(&mut *db)
            .await?;
    if !owned {
        return Err(missing("项目不存在"));
    }
    if let Some(unit) = unit {
        require_unit(db, project, unit).await?;
    }
    let tasks = outputs::tasks(db, user, project, unit).await?;
    outputs::reconcile(db, user, project, &tasks).await?;
    Ok((workflows(db, project, unit).await?, tasks))
}
