//! Quarantine pre-existing Go work on the first import. Rust submissions after
//! that boundary (including ones in the same workspace) use normal recovery.
use super::{DbError, Kind, MigrationReport, RUST_SCHEMA, SqliteConnection, SqlitePool};
use chrono::Utc;
use serde::Serialize;
use sqlx::FromRow;

pub(super) const NAME: &str = "classify-source-and-isolate-legacy-jobs";

#[derive(Debug, Clone, Default, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HoldCount {
    pub tasks: i64,
    pub workflows: i64,
    pub charges: i64,
}

pub async fn hold_count(pool: &SqlitePool) -> Result<HoldCount, DbError> {
    counts(&mut *pool.acquire().await?).await
}

pub(super) async fn counts(db: &mut SqliteConnection) -> Result<HoldCount, DbError> {
    Ok(sqlx::query_as(
        "SELECT count(*) FILTER(WHERE kind='task') tasks,
            count(*) FILTER(WHERE kind='workflow') workflows,
            count(*) FILTER(WHERE kind='charge') charges FROM rs_legacy_holds",
    )
    .fetch_one(db)
    .await?)
}

const TASKS:&str="SELECT 'task',user_id,id,status FROM tasks
    WHERE status IN ('queued','running','text_replay','held','pending')
    OR provider_cancel_status='requested'
    OR lower(coalesce(beef_billing_state,'')) IN ('pending','reserved')
    OR lower(coalesce(beef_usage_state,'')) IN ('pending','reserved')
    OR (status='failed' AND (coalesce(provider_request_id,'')<>'' OR coalesce(image_job_id,'')<>'' OR
      error_code IN ('SUBMISSION_UNKNOWN','PROVIDER_POLL_PENDING','DELIVERY_PENDING','BINDING_PENDING','BILLING_PENDING')))
    OR EXISTS(SELECT 1 FROM dxtv_team_generation_charges c WHERE c.team_id=tasks.user_id
         AND c.task_id=tasks.id AND c.status='reserved')";
const CHARGES: &str =
    "SELECT 'charge',team_id,id,status FROM dxtv_team_generation_charges WHERE status='reserved'";
const RUNS: &str = "SELECT 'workflow',user_id,id,status FROM canvas_workflow_runs
    WHERE status IN ('running','queued','waiting_selection','waiting','paused','pending')";

pub(super) async fn pending(db: &mut SqliteConnection) -> Result<HoldCount, DbError> {
    Ok(sqlx::query_as(&format!(
        "SELECT (SELECT count(*) FROM ({TASKS})) tasks,
        (SELECT count(*) FROM ({RUNS})) workflows, (SELECT count(*) FROM ({CHARGES})) charges"
    ))
    .fetch_one(db)
    .await?)
}

pub(crate) async fn register(
    db: &mut SqliteConnection,
    report: &MigrationReport,
) -> Result<(), DbError> {
    if report.rust_version > 0 {
        return Ok(());
    }
    sqlx::query("CREATE TABLE rs_schema_migrations(
        version INTEGER PRIMARY KEY,name TEXT NOT NULL,source_version INTEGER NOT NULL,applied_at TEXT NOT NULL)")
        .execute(&mut *db).await?;
    sqlx::query(
        "CREATE TABLE rs_legacy_holds(
        kind TEXT NOT NULL,owner_id TEXT NOT NULL,identity TEXT NOT NULL,original_state TEXT NOT NULL,
        PRIMARY KEY(kind,owner_id,identity))",
    )
    .execute(&mut *db)
    .await?;
    if report.kind == Kind::GoCurrent {
        // Earlier branches occasionally retained all records but no Workspace row.
        // A team id is never a personal owner. Multiple owners require a restore.
        if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM workspaces)")
            .fetch_one(&mut *db)
            .await?
        {
            let owners = sqlx::query_scalar::<_, String>(
                "SELECT user_id FROM (
                SELECT user_id FROM projects UNION SELECT user_id FROM resources
                UNION SELECT user_id FROM tasks UNION SELECT user_id FROM canvas_projects
                UNION SELECT user_id FROM assets)
                WHERE trim(coalesce(user_id,''))<>'' AND user_id NOT IN (SELECT id FROM dxtv_teams)
                LIMIT 2",
            )
            .fetch_all(&mut *db)
            .await?;
            match owners.as_slice() {
                [] => {}
                [owner] => {
                    sqlx::query("INSERT INTO workspaces(id,name,created_at,updated_at) VALUES(?1,'本地工作区',?2,?2)")
                        .bind(owner).bind(Utc::now().to_rfc3339()).execute(&mut *db).await?;
                }
                _ => {
                    return Err(DbError::Conflict(
                        "历史库缺少原工作区且存在多个归属，请核对完整冷备".into(),
                    ));
                }
            }
        }
        for query in [TASKS, CHARGES, RUNS] {
            sqlx::query(&format!(
                "INSERT INTO rs_legacy_holds(kind,owner_id,identity,original_state) {query}"
            ))
            .execute(&mut *db)
            .await?;
        }
    }
    sqlx::query(
        "INSERT INTO rs_schema_migrations(version,name,source_version,applied_at) VALUES(?,?,?,?)",
    )
    .bind(RUST_SCHEMA)
    .bind(NAME)
    .bind(report.current)
    .bind(Utc::now().to_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}
