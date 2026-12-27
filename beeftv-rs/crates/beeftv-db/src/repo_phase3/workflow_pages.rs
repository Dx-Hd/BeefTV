//! 模板列表按最后编辑时间和模板 ID 倒序。一次浏览只读取同一工作区的同一版目录。
use super::{CanvasWorkflowRow, DbError, SqlitePool};
use sha2::{Digest, Sha256};

pub const MAX_LIMIT: i64 = 500;
pub const MAX_CURSOR: usize = 2048;

pub(crate) async fn ensure(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for sql in [
        "CREATE TABLE IF NOT EXISTS rs_workflow_library_versions(user_id TEXT PRIMARY KEY NOT NULL,version INTEGER NOT NULL)",
        "CREATE INDEX IF NOT EXISTS rs_workflow_library_order ON canvas_workflows(
            user_id,coalesce(cast(updated_at AS TEXT),'') DESC,id DESC)",
        "CREATE TRIGGER IF NOT EXISTS rs_workflow_library_added AFTER INSERT ON canvas_workflows
            WHEN NEW.user_id IS NOT NULL BEGIN
            INSERT INTO rs_workflow_library_versions VALUES (NEW.user_id,1)
            ON CONFLICT(user_id) DO UPDATE SET version=version+1; END",
        "CREATE TRIGGER IF NOT EXISTS rs_workflow_library_removed AFTER DELETE ON canvas_workflows
            WHEN OLD.user_id IS NOT NULL BEGIN
            INSERT INTO rs_workflow_library_versions VALUES (OLD.user_id,1)
            ON CONFLICT(user_id) DO UPDATE SET version=version+1; END",
        "CREATE TRIGGER IF NOT EXISTS rs_workflow_library_changed AFTER UPDATE ON canvas_workflows
            WHEN OLD.user_id IS NOT NEW.user_id OR OLD.id IS NOT NEW.id OR OLD.revision IS NOT NEW.revision
            OR OLD.updated_at IS NOT NEW.updated_at OR OLD.name IS NOT NEW.name OR OLD.description IS NOT NEW.description
            OR OLD.definition_json IS NOT NEW.definition_json OR OLD.created_at IS NOT NEW.created_at BEGIN
            INSERT INTO rs_workflow_library_versions SELECT NEW.user_id,1 WHERE NEW.user_id IS NOT NULL
            ON CONFLICT(user_id) DO UPDATE SET version=version+1;
            INSERT INTO rs_workflow_library_versions SELECT OLD.user_id,1
            WHERE OLD.user_id IS NOT NULL AND OLD.user_id IS NOT NEW.user_id
            ON CONFLICT(user_id) DO UPDATE SET version=version+1; END",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub struct Page {
    pub rows: Vec<CanvasWorkflowRow>,
    pub next: Option<String>,
}

fn invalid() -> DbError {
    DbError::Invalid("工作流列表游标无效，请刷新".into())
}
fn fingerprint(user: &str, team: bool, position: &str) -> String {
    hex::encode(Sha256::digest(
        serde_json::json!(["workflow-page-v1", team, user, position]).to_string(),
    ))
}
fn encode(
    user: &str,
    team: bool,
    version: i64,
    updated: &str,
    id: &str,
) -> Result<String, DbError> {
    let position = hex::encode(serde_json::json!([version, updated, id]).to_string());
    let raw = format!("{}.{}", fingerprint(user, team, &position), position);
    if raw.len() > MAX_CURSOR {
        return Err(invalid());
    }
    Ok(raw)
}
fn decode(user: &str, team: bool, raw: &str) -> Result<(i64, String, String), DbError> {
    if raw.len() > MAX_CURSOR {
        return Err(invalid());
    }
    let (hash, data) = raw.split_once('.').ok_or_else(invalid)?;
    if hash != fingerprint(user, team, data) {
        return Err(invalid());
    }
    let position: (i64, String, String) =
        serde_json::from_slice(&hex::decode(data).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
    if position.0 < 0 || position.2.is_empty() {
        return Err(invalid());
    }
    Ok(position)
}

pub async fn page(
    pool: &SqlitePool,
    user: &str,
    team: bool,
    limit: i64,
    cursor: Option<&str>,
) -> Result<Page, DbError> {
    if user.trim().is_empty() || !(1..=MAX_LIMIT).contains(&limit) {
        return Err(DbError::Invalid(format!(
            "每次应读取 1 至 {MAX_LIMIT} 个工作流"
        )));
    }
    let after = cursor.map(|raw| decode(user, team, raw)).transpose()?;
    let mut tx = pool.begin().await?;
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM rs_workflow_library_versions WHERE user_id=?")
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or_default();
    if after.as_ref().is_some_and(|v| v.0 != version) {
        return Err(DbError::Conflict("工作流列表已变化，请刷新后继续".into()));
    }
    // 游标只表示排序位置。无论游标内容，归属始终取自当前鉴权工作区。
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
       "SELECT id,user_id,coalesce(revision,1) AS revision, coalesce(name,'') AS name,
           coalesce(description,'') AS description,coalesce(definition_json,'{}') AS definition_json,
           '' AS recipe_cipher, coalesce(cast(created_at AS TEXT),'') AS created_at,
           coalesce(cast(updated_at AS TEXT),'') AS updated_at FROM canvas_workflows WHERE user_id=",
    );
    sql.push_bind(user);
    if let Some((_, updated, id)) = after {
        sql.push(" AND (coalesce(cast(updated_at AS TEXT),''),id)<(")
            .push_bind(updated)
            .push(",")
            .push_bind(id)
            .push(")");
    }
    sql.push(" ORDER BY coalesce(cast(updated_at AS TEXT),'') DESC,id DESC LIMIT ")
        .push_bind(limit + 1);
    let mut rows = sql
        .build_query_as::<CanvasWorkflowRow>()
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let next = if rows.len() > limit as usize {
        rows.pop();
        let end = rows.last().ok_or_else(invalid)?;
        Some(encode(user, team, version, &end.updated_at, &end.id)?)
    } else {
        None
    };
    Ok(Page { rows, next })
}
