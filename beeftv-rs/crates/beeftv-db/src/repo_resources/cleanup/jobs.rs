use super::*;
use sqlx::FromRow;

#[derive(FromRow)]
pub struct Job {
    pub(super) kind: String,
    pub(super) target: String,
    pub(super) stamp: String,
}

pub(in crate::repo_resources) async fn ensure(db: &mut SqliteConnection) -> Result<()> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS rs_resource_cleanup (
            user_id TEXT NOT NULL,kind TEXT NOT NULL,target TEXT NOT NULL,stamp TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,due INTEGER NOT NULL,
            PRIMARY KEY(user_id,kind,target))",
        "CREATE INDEX IF NOT EXISTS idx_rs_resource_cleanup_due ON rs_resource_cleanup(user_id,due)",
        "CREATE TABLE IF NOT EXISTS resource_deletion_jobs (
            id TEXT PRIMARY KEY,user_id TEXT,resource_id TEXT,provider TEXT,endpoint TEXT,bucket TEXT,
            storage_setting_id TEXT,object_key TEXT,status TEXT,attempts INTEGER,last_error TEXT,
            next_attempt_at DATETIME,lease_owner TEXT,lease_expires_at DATETIME,created_at DATETIME,updated_at DATETIME)",
    ] {
        sqlx::query(sql).execute(&mut *db).await?;
    }
    Ok(())
}

// Only schedule local files registered by this version. Pre-migration originals may
// have references in a non-loaded workspace or an old client's offline database.
pub(in crate::repo_resources) async fn track(
    db: &mut SqliteConnection,
    r: &ResourceRow,
) -> Result<()> {
    if r.provider != "local" || r.object_key.is_empty() {
        return Ok(());
    }
    sqlx::query("INSERT INTO rs_resource_cleanup(user_id,kind,target,stamp,due)
        VALUES(?,'detached',?,?,unixepoch()+?)
        ON CONFLICT(user_id,kind,target) DO UPDATE SET stamp=excluded.stamp,due=excluded.due,attempts=0")
        .bind(&r.user_id).bind(&r.id).bind(&r.object_key).bind(if r.status=="ready"{86400}else{3600})
        .execute(db).await?;
    Ok(())
}

pub async fn schedule_asset(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    expected: &str,
) -> Result<Checked<Job>> {
    if user.is_empty() || id.trim().is_empty() || !matches!(expected, "" | "archived") {
        return Err(DbError::Invalid("删除条件无效".into()));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let item = snapshot(&mut tx, user, id, expected)
        .await?
        .ok_or_else(|| DbError::NotFound("素材不存在".into()))?;
    let refs = asset_references_in(&mut tx, user, id).await?;
    if !refs.is_empty() {
        return Ok(Checked::Blocked(refs));
    }
    sqlx::query("INSERT INTO rs_resource_cleanup(user_id,kind,target,stamp,due)
        VALUES(?,'asset',?,?,unixepoch()+30)
        ON CONFLICT(user_id,kind,target) DO UPDATE SET stamp=excluded.stamp,due=excluded.due,attempts=0")
        .bind(user).bind(id).bind(&item.stamp).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Checked::Ready(Job {
        kind: "asset".into(),
        target: id.to_owned(),
        stamp: item.stamp,
    }))
}

const AVAILABLE:&str="user_id=? AND coalesce(nullif(provider,''),'local')='local'
    AND (status='pending' OR (status='processing' AND (lease_expires_at IS NULL OR unixepoch(lease_expires_at)<=unixepoch())))
    AND (next_attempt_at IS NULL OR unixepoch(next_attempt_at)<=unixepoch())";

pub async fn due(pool: &SqlitePool, user: &str) -> Result<Vec<Job>> {
    let mut jobs = sqlx::query_as(
        "SELECT kind,target,stamp FROM rs_resource_cleanup WHERE user_id=? AND due<=unixepoch()
        ORDER BY due,target LIMIT 16",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    let old:Vec<Job>=sqlx::query_as(&format!("SELECT 'legacy' kind,id target,object_key stamp FROM resource_deletion_jobs WHERE {AVAILABLE}
        ORDER BY next_attempt_at,id LIMIT 16")).bind(user).fetch_all(pool).await?;
    jobs.extend(old);
    Ok(jobs)
}

pub async fn defer(pool: &SqlitePool, user: &str, job: &Job) -> Result<()> {
    if job.kind == "legacy" {
        sqlx::query(&format!("UPDATE resource_deletion_jobs SET status='pending',attempts=coalesce(attempts,0)+1,
            next_attempt_at=datetime('now','+1 minute'),lease_owner='',lease_expires_at=NULL,
            last_error='文件仍受保护或清理未完成',updated_at=CURRENT_TIMESTAMP WHERE {AVAILABLE} AND id=? AND object_key=?"))
            .bind(user).bind(&job.target).bind(&job.stamp).execute(pool).await?;
    } else {
        sqlx::query("UPDATE rs_resource_cleanup SET due=unixepoch()+min(3600,15*(1<<min(attempts,8))), attempts=attempts+1
            WHERE user_id=? AND kind=? AND target=? AND stamp=?")
            .bind(user).bind(&job.kind).bind(&job.target).bind(&job.stamp).execute(pool).await?;
    }
    Ok(())
}

// A Go outbox row may be the only description left after the old transaction.
// A storage alias or a newly restored business record always wins over the job.
pub(super) async fn legacy(mut tx: Write, user: &str, job: &Job) -> Result<Checked<Deletion>> {
    let old:Option<(String,String)>=sqlx::query_as(&format!(
        "DELETE FROM resource_deletion_jobs WHERE {AVAILABLE} AND id=? AND object_key=? RETURNING resource_id,object_key"))
        .bind(user).bind(&job.target).bind(&job.stamp).fetch_optional(&mut *tx).await?;
    let Some((id, key)) = old else {
        return Ok(Checked::Changed);
    };
    if id.trim().is_empty()
        || key.is_empty()
        || !resource_references_in(&mut tx, user, &id).await?.is_empty()
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE id=? OR object_key=?)",
        )
        .bind(&id)
        .bind(&key)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(DbError::Conflict("原删除工单对应的文件仍受保护".into()));
    }
    Ok(Checked::Ready(Deletion {
        tx,
        files: vec![],
        legacy_key: Some(key),
    }))
}
