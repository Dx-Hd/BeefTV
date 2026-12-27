//! 私有生成参数与模板/运行在同一事务保存。原资源 ID 独立留存，用于精确的删除保护。
use crate::DbError;
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::BTreeSet;

#[derive(Default)]
pub struct Snapshot {
    pub definition: String,
    pub cipher: String,
    pub references: BTreeSet<String>,
}
impl From<String> for Snapshot {
    fn from(definition: String) -> Self {
        Self {
            definition,
            ..Default::default()
        }
    }
}

pub(crate) async fn ensure(pool: &SqlitePool) -> Result<(), DbError> {
    sqlx::query("CREATE TABLE IF NOT EXISTS canvas_workflow_resources(owner_id TEXT NOT NULL,resource_id TEXT NOT NULL,user_id TEXT NOT NULL,PRIMARY KEY(owner_id,resource_id))").execute(pool).await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS rs_workflow_resource_owner ON canvas_workflow_resources(user_id,resource_id)").execute(pool).await?;
    Ok(())
}

pub(super) async fn protect(
    tx: &mut SqliteConnection,
    user: &str,
    owner: &str,
    ids: &BTreeSet<String>,
) -> Result<(), DbError> {
    for id in ids {
        let count = sqlx::query(
            "INSERT INTO canvas_workflow_resources(owner_id,resource_id,user_id)
           SELECT ?,id,user_id FROM resources WHERE user_id=? AND id=? AND status='ready'
           ON CONFLICT(owner_id,resource_id) DO UPDATE SET user_id=excluded.user_id
           WHERE user_id=excluded.user_id",
        )
        .bind(owner)
        .bind(user)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if count.rows_affected() != 1 {
            return Err(DbError::Conflict(
                "配方中的素材已被移除，请重新保存工作流".into(),
            ));
        }
    }
    Ok(())
}

pub async fn source(pool: &SqlitePool, user: &str, id: &str) -> Result<Option<String>, DbError> {
    let has:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='workflow_source_cipher')").fetch_one(pool).await?;
    if !has {
        return Ok(None);
    }
    Ok(sqlx::query_scalar("SELECT workflow_source_cipher FROM tasks WHERE id=? AND user_id=? AND coalesce(workflow_source_cipher,'')<>''")
        .bind(id).bind(user).fetch_optional(pool).await?)
}
pub async fn run(pool: &SqlitePool, user: &str, id: &str) -> Result<String, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(recipe_cipher,'') FROM canvas_workflow_runs WHERE user_id=? AND id=?",
    )
    .bind(user)
    .bind(id)
    .fetch_one(pool)
    .await?)
}
