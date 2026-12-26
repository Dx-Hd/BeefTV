//! 诊断查询在 SQL 投影处排除提示词、媒体、请求响应、原始日志和连接凭据。
mod evidence;
use crate::DbError;
pub use evidence::{Scope, Snapshot, Source, read};
use sqlx::{FromRow, SqlitePool};

#[derive(FromRow)]
pub struct Totals {
    pub providers: i64,
    pub active: i64,
    pub projects: i64,
    pub canvases: i64,
    pub resources: i64,
}
pub async fn totals(pool: &SqlitePool, user: &str) -> Result<Totals, DbError> {
    Ok(sqlx::query_as(
        "SELECT
         (SELECT count(*) FROM model_channels WHERE user_id=?1 AND deleted_at IS NULL) AS providers,
         (SELECT count(*) FROM tasks WHERE user_id=?1 AND status IN ('queued','running','text_replay')) AS active,
         (SELECT count(*) FROM projects WHERE user_id=?1) AS projects,
         (SELECT count(*) FROM canvas_projects WHERE user_id=?1) AS canvases,
         (SELECT count(*) FROM resources WHERE user_id=?1) AS resources",
    ).bind(user).fetch_one(pool).await?)
}

pub async fn storage_in_use(pool: &SqlitePool) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE coalesce(provider,'local')='local' AND status='ready')")
        .fetch_one(pool).await?)
}

pub async fn memory_writable(pool: &SqlitePool) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("CREATE TEMP TABLE rs_diagnostic_write_test (ok INTEGER NOT NULL)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO rs_diagnostic_write_test VALUES (1)")
        .execute(&mut *tx)
        .await?;
    let verified: bool = sqlx::query_scalar("SELECT ok FROM rs_diagnostic_write_test")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(verified)
}
