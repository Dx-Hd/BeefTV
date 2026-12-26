//! 方舟素材与上游视频任务分开记账。保留 Go 的 resource_id/project_name 唯一键。
use crate::DbError;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

mod grants;
pub use grants::*;

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for stmt in [
        "CREATE TABLE IF NOT EXISTS ark_private_asset_bindings(
          id TEXT PRIMARY KEY,user_id TEXT NOT NULL,resource_id TEXT NOT NULL,project_name TEXT NOT NULL,
          asset_group_id TEXT NOT NULL DEFAULT '',ark_asset_id TEXT NOT NULL DEFAULT '',status TEXT NOT NULL,
          error TEXT NOT NULL DEFAULT '',created_at DATETIME NOT NULL,updated_at DATETIME NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_ark_private_asset_binding_resource_project ON ark_private_asset_bindings(resource_id,project_name)",
        "CREATE TABLE IF NOT EXISTS rs_ark_binding_history(user_id TEXT NOT NULL,resource_id TEXT NOT NULL,
          scope_key TEXT NOT NULL,resource_tag TEXT NOT NULL,binding_json TEXT NOT NULL,
          PRIMARY KEY(user_id,resource_id,scope_key,resource_tag))",
        "CREATE TABLE IF NOT EXISTS rs_ark_groups(scope_key TEXT PRIMARY KEY,asset_group_id TEXT NOT NULL)",
        "CREATE TABLE IF NOT EXISTS rs_ark_asset_owners(asset_digest TEXT NOT NULL,scope_key TEXT NOT NULL,
             PRIMARY KEY(asset_digest,scope_key))",
        "CREATE TABLE IF NOT EXISTS rs_ark_source_grants(ticket_hash TEXT PRIMARY KEY,user_id TEXT NOT NULL,
          resource_id TEXT NOT NULL,scope_key TEXT NOT NULL,resource_tag TEXT NOT NULL,task_id TEXT NOT NULL,
          expires_at INTEGER NOT NULL,read_count INTEGER NOT NULL DEFAULT 0)",
        "CREATE INDEX IF NOT EXISTS rs_ark_sources_expiry ON rs_ark_source_grants(expires_at)",
        "CREATE TABLE IF NOT EXISTS rs_ark_preparations(task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
          user_id TEXT NOT NULL,scope_key TEXT NOT NULL,request_tag TEXT NOT NULL)",
    ]{sqlx::query(stmt).execute(&mut *tx).await?;}
    let fields: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('ark_private_asset_bindings')")
            .fetch_all(&mut *tx)
            .await?;
    for (key, kind) in [
        ("scope_key", "TEXT NOT NULL DEFAULT ''"),
        ("resource_tag", "TEXT NOT NULL DEFAULT ''"),
        ("sync_phase", "TEXT NOT NULL DEFAULT ''"),
        ("sync_revision", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !fields.iter().any(|s| s == key) {
            sqlx::query(&format!(
                "ALTER TABLE ark_private_asset_bindings ADD COLUMN {key} {kind}"
            ))
            .execute(&mut *tx)
            .await?;
        }
    }
    if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('rs_ark_source_grants') WHERE name='read_count')")
        .fetch_one(&mut *tx).await?{
        sqlx::query("ALTER TABLE rs_ark_source_grants ADD COLUMN read_count INTEGER NOT NULL DEFAULT 0").execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub const SETTINGS: &str = "ark_private_assets";
#[derive(FromRow)]
pub struct Settings {
    pub value_json: String,
    pub updated_by: String,
    pub created_at: String,
    pub updated_at: String,
}

pub async fn settings(pool: &SqlitePool) -> Result<Option<Settings>, DbError> {
    Ok(sqlx::query_as("SELECT value_json,coalesce(updated_by,'') AS updated_by,
        cast(coalesce(created_at,'') AS TEXT) AS created_at,cast(coalesce(updated_at,'') AS TEXT) AS updated_at
        FROM system_settings WHERE key=?").bind(SETTINGS).fetch_optional(pool).await?)
}

pub async fn save_settings(
    pool: &SqlitePool,
    previous: Option<&str>,
    next: &str,
    actor: &str,
) -> Result<(), DbError> {
    let now = Utc::now().to_rfc3339();
    let result = if let Some(prev) = previous {
        sqlx::query("UPDATE system_settings SET value_json=?,updated_by=?,updated_at=? WHERE key=? AND value_json=?")
            .bind(next).bind(actor).bind(&now).bind(SETTINGS).bind(prev).execute(pool).await?
    } else {
        sqlx::query("INSERT INTO system_settings(key,value_json,updated_by,created_at,updated_at) VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING")
            .bind(SETTINGS).bind(next).bind(actor).bind(&now).bind(&now).execute(pool).await?
    };
    if result.rows_affected() != 1 {
        return Err(conflict());
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize, FromRow)]
pub struct Binding {
    pub id: String,
    pub user_id: String,
    pub resource_id: String,
    pub project_name: String,
    pub asset_group_id: String,
    pub ark_asset_id: String,
    pub status: String,
    pub error: String,
    pub sync_phase: String,
    pub scope_key: String,
    pub resource_tag: String,
    pub sync_revision: i64,
    pub created_at: String,
}
pub struct Source<'a> {
    pub owner: &'a str,
    pub resource: &'a str,
    pub project: &'a str,
    pub scope: &'a str,
    pub tag: &'a str,
    pub legacy_group: &'a str,
}

fn conflict() -> DbError {
    DbError::Conflict("方舟素材状态已变化，请刷新后重试".into())
}

pub async fn acquire(pool: &SqlitePool, src: Source<'_>) -> Result<Binding, DbError> {
    if [src.owner, src.resource, src.project, src.scope, src.tag]
        .iter()
        .any(|s| s.trim().is_empty())
    {
        return Err(DbError::Invalid("方舟素材绑定参数不完整".into()));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let ready: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE user_id=? AND id=? AND status='ready')",
    )
    .bind(src.owner)
    .bind(src.resource)
    .fetch_one(&mut *tx)
    .await?;
    if !ready {
        return Err(DbError::NotFound("参考素材不存在或尚未就绪".into()));
    }
    let old:Option<Binding>=sqlx::query_as("SELECT id,user_id,resource_id,project_name,coalesce(asset_group_id,'') AS asset_group_id,
        coalesce(ark_asset_id,'') AS ark_asset_id,coalesce(status,'') AS status,coalesce(error,'') AS error,
        sync_phase,scope_key,resource_tag,sync_revision,cast(coalesce(created_at,'') AS TEXT) AS created_at
        FROM ark_private_asset_bindings WHERE resource_id=? AND project_name=?")
        .bind(src.resource).bind(src.project).fetch_optional(&mut *tx).await?;
    if let Some(mut b) = old {
        if b.user_id != src.owner {
            return Err(DbError::Forbidden("方舟素材归属不一致".into()));
        }
        if b.scope_key == src.scope && b.resource_tag == src.tag {
            tx.commit().await?;
            return Ok(b);
        }
        // Go 旧库没有账号摘要。只有同一个已配置的组可以证明旧 ID 属于当前上游账号。
        if b.scope_key.is_empty()
            && ((!src.legacy_group.is_empty() && src.legacy_group == b.asset_group_id)
                || (b.asset_group_id.is_empty() && b.ark_asset_id.is_empty()))
        {
            sqlx::query(
                "UPDATE ark_private_asset_bindings SET scope_key=?,resource_tag=? WHERE id=?",
            )
            .bind(src.scope)
            .bind(src.tag)
            .bind(&b.id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            b.scope_key = src.scope.into();
            b.resource_tag = src.tag.into();
            return Ok(b);
        }
        // 切换账号或资源版本时不复用旧的审核结果。切回已核对的版本可恢复原绑定。
        if !b.scope_key.is_empty() {
            sqlx::query("INSERT OR REPLACE INTO rs_ark_binding_history(user_id,resource_id,scope_key,resource_tag,binding_json) VALUES(?,?,?,?,?)")
                .bind(&b.user_id).bind(&b.resource_id).bind(&b.scope_key).bind(&b.resource_tag)
                .bind(serde_json::to_string(&b).map_err(|_|conflict())?).execute(&mut *tx).await?;
        }
        sqlx::query("DELETE FROM ark_private_asset_bindings WHERE id=?")
            .bind(&b.id)
            .execute(&mut *tx)
            .await?;
    }
    let cached:Option<String>=sqlx::query_scalar("SELECT binding_json FROM rs_ark_binding_history WHERE user_id=? AND resource_id=? AND scope_key=? AND resource_tag=?")
        .bind(src.owner).bind(src.resource).bind(src.scope).bind(src.tag).fetch_optional(&mut *tx).await?;
    let now = Utc::now().to_rfc3339();
    let b = if let Some(json) = cached {
        let b: Binding = serde_json::from_str(&json).map_err(|_| conflict())?;
        if b.user_id != src.owner
            || b.project_name != src.project
            || b.resource_id != src.resource
            || b.scope_key != src.scope
            || b.resource_tag != src.tag
        {
            return Err(conflict());
        }
        b
    } else {
        Binding {
            id: Uuid::new_v4().to_string(),
            user_id: src.owner.into(),
            resource_id: src.resource.into(),
            project_name: src.project.into(),
            status: "creating".into(),
            asset_group_id: String::new(),
            ark_asset_id: String::new(),
            error: String::new(),
            scope_key: src.scope.into(),
            resource_tag: src.tag.into(),
            sync_phase: "new".into(),
            sync_revision: 0,
            created_at: now.clone(),
        }
    };
    sqlx::query("INSERT INTO ark_private_asset_bindings
       (id,user_id,resource_id,project_name,asset_group_id,ark_asset_id,status,error,scope_key,resource_tag,sync_phase,sync_revision,created_at,updated_at)
       VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
       .bind(&b.id).bind(&b.user_id).bind(&b.resource_id).bind(&b.project_name).bind(&b.asset_group_id)
       .bind(&b.ark_asset_id).bind(&b.status).bind(&b.error).bind(&b.scope_key).bind(&b.resource_tag)
       .bind(&b.sync_phase).bind(b.sync_revision).bind(&b.created_at).bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(b)
}

pub async fn save(pool: &SqlitePool, b: &mut Binding) -> Result<(), DbError> {
    let changed = sqlx::query(
        "UPDATE ark_private_asset_bindings SET asset_group_id=?,ark_asset_id=?,status=?,error=?,
      sync_phase=?,sync_revision=sync_revision+1,updated_at=?
      WHERE id=? AND user_id=? AND scope_key=? AND resource_tag=? AND sync_revision=?",
    )
    .bind(&b.asset_group_id)
    .bind(&b.ark_asset_id)
    .bind(&b.status)
    .bind(&b.error)
    .bind(&b.sync_phase)
    .bind(Utc::now().to_rfc3339())
    .bind(&b.id)
    .bind(&b.user_id)
    .bind(&b.scope_key)
    .bind(&b.resource_tag)
    .bind(b.sync_revision)
    .execute(pool)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(conflict());
    }
    b.sync_revision += 1;
    Ok(())
}
pub async fn group(pool: &SqlitePool, scope: &str) -> Result<Option<String>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT asset_group_id FROM rs_ark_groups WHERE scope_key=?")
            .bind(scope)
            .fetch_optional(pool)
            .await?,
    )
}
pub async fn save_group(pool: &SqlitePool, scope: &str, group: &str) -> Result<String, DbError> {
    sqlx::query(
        "INSERT INTO rs_ark_groups(scope_key,asset_group_id) VALUES(?,?) ON CONFLICT DO NOTHING",
    )
    .bind(scope)
    .bind(group)
    .execute(pool)
    .await?;
    self::group(pool, scope).await?.ok_or_else(conflict)
}
