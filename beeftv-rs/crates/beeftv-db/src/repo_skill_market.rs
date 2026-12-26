//! 个人技能市场。投稿与助手共用草稿，云端提交号只绑定创建它的市场站点。
use crate::{Database, DbError};
use chrono::Utc;
use serde_json::Value;
use sqlx::SqlitePool;
type Result<T> = std::result::Result<T, DbError>;

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for stmt in [
        "CREATE TABLE IF NOT EXISTS rs_skill_market_auth(
          user_id TEXT PRIMARY KEY,sealed TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE TABLE IF NOT EXISTS rs_skill_market_targets(
          user_id TEXT NOT NULL,plan_id TEXT NOT NULL,endpoint_hash TEXT NOT NULL,
          PRIMARY KEY(user_id,plan_id))",
        "CREATE TABLE IF NOT EXISTS rs_skill_market_origins(
          user_id TEXT NOT NULL,skill_id TEXT NOT NULL,endpoint_hash TEXT NOT NULL,
          PRIMARY KEY(user_id,skill_id))",
        "CREATE TABLE IF NOT EXISTS rs_skill_market_snapshots(
          user_id TEXT NOT NULL,archive_sha256 TEXT NOT NULL,archive BLOB NOT NULL,PRIMARY KEY(user_id,archive_sha256))",
        "CREATE TRIGGER IF NOT EXISTS rs_skill_market_forget_source AFTER DELETE ON skills BEGIN
          DELETE FROM rs_skill_market_origins WHERE user_id=OLD.owner_id AND skill_id=OLD.id;
        END",
        "CREATE TABLE IF NOT EXISTS rs_skill_market_cache(
          user_id TEXT NOT NULL,origin TEXT NOT NULL,name TEXT NOT NULL,payload TEXT NOT NULL,
          expires_at INTEGER NOT NULL,PRIMARY KEY(user_id,origin,name))",
        "CREATE INDEX IF NOT EXISTS rs_skill_publish_history ON rs_skill_publish_plans(user_id,created_at)",
    ]{
        sqlx::query(stmt).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
fn invalid() -> DbError {
    DbError::Invalid("技能市场记录无效".into())
}
fn user_id(user: &str) -> Result<&str> {
    if user.trim().is_empty() {
        return Err(DbError::Forbidden("请先选择工作区".into()));
    }
    Ok(user)
}

pub async fn authorization(db: &Database, user: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT sealed FROM rs_skill_market_auth WHERE user_id=?")
            .bind(user_id(user)?)
            .fetch_optional(db.pool())
            .await?,
    )
}
// 空值记录已主动断开，防止旧版 Go 文件在重启后重新授予权限。
pub async fn save_authorization(db: &Database, user: &str, sealed: &str) -> Result<()> {
    if !sealed.is_empty() && !sealed.starts_with("enc:v1:") {
        return Err(invalid());
    }
    sqlx::query(
        "INSERT INTO rs_skill_market_auth(user_id,sealed,updated_at) VALUES(?,?,?)
        ON CONFLICT(user_id) DO UPDATE SET sealed=excluded.sealed,updated_at=excluded.updated_at",
    )
    .bind(user_id(user)?)
    .bind(sealed)
    .bind(Utc::now().to_rfc3339())
    .execute(db.pool())
    .await?;
    Ok(())
}

pub async fn cache(
    db: &Database,
    user: &str,
    origin: &str,
    name: &str,
) -> Result<Option<(Value, bool)>> {
    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT payload,expires_at FROM rs_skill_market_cache
        WHERE user_id=? AND origin=? AND name=?",
    )
    .bind(user_id(user)?)
    .bind(origin)
    .bind(name)
    .fetch_optional(db.pool())
    .await?;
    row.map(|(body, until)| {
        Ok((
            serde_json::from_str(&body).map_err(|_| invalid())?,
            until > Utc::now().timestamp(),
        ))
    })
    .transpose()
}
pub async fn save_cache(
    db: &Database,
    user: &str,
    origin: &str,
    name: &str,
    value: &Value,
    ttl: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO rs_skill_market_cache(user_id,origin,name,payload,expires_at) VALUES(?,?,?,?,?)
        ON CONFLICT(user_id,origin,name) DO UPDATE SET payload=excluded.payload,expires_at=excluded.expires_at")
        .bind(user_id(user)?).bind(origin).bind(name).bind(value.to_string()).bind(Utc::now().timestamp()+ttl)
        .execute(db.pool()).await?;
    Ok(())
}

pub struct Plan {
    pub data: Value,
    pub endpoint: String,
    original: String,
    canvas: String,
}
fn decode_plan((id, canvas, body, endpoint): (String, String, String, String)) -> Result<Plan> {
    let data: Value = serde_json::from_str(&body).map_err(|_| invalid())?;
    if data["planId"] != id || data["canvasId"].as_str().unwrap_or_default() != canvas {
        return Err(invalid());
    }
    Ok(Plan {
        data,
        endpoint,
        original: body,
        canvas,
    })
}
const PLANS:&str="SELECT p.plan_id,p.canvas_id,p.payload,coalesce(t.endpoint_hash,'') FROM rs_skill_publish_plans p
 LEFT JOIN rs_skill_market_targets t ON t.user_id=p.user_id AND t.plan_id=p.plan_id
 WHERE p.user_id=?1 AND (p.canvas_id='' OR EXISTS(SELECT 1 FROM canvas_projects c WHERE c.id=p.canvas_id AND c.user_id=p.user_id))";
pub async fn list(db: &Database, user: &str) -> Result<Vec<Value>> {
    let rows = sqlx::query_as(&format!(
        "{PLANS} ORDER BY p.created_at DESC,p.plan_id DESC"
    ))
    .bind(user_id(user)?)
    .fetch_all(db.pool())
    .await?;
    rows.into_iter()
        .map(|row| decode_plan(row).map(|p| p.data))
        .collect()
}
pub async fn imported(db: &Database, user: &str) -> Result<std::collections::HashSet<String>> {
    Ok(
        sqlx::query_scalar("SELECT plan_id FROM rs_skill_publish_plans WHERE user_id=?")
            .bind(user_id(user)?)
            .fetch_all(db.pool())
            .await?
            .into_iter()
            .collect(),
    )
}
pub async fn plan(db: &Database, user: &str, id: &str) -> Result<Plan> {
    let row = sqlx::query_as(&format!("{PLANS} AND p.plan_id=?2"))
        .bind(user_id(user)?)
        .bind(id)
        .fetch_optional(db.pool())
        .await?
        .ok_or_else(|| DbError::NotFound("投稿草稿不存在".into()))?;
    decode_plan(row)
}
pub async fn insert(db: &Database, user: &str, data: &Value, archive: Option<&[u8]>) -> Result<()> {
    let legacy = archive.is_none();
    let id = data["planId"].as_str().ok_or_else(invalid)?;
    let skill = data["skillId"].as_str().ok_or_else(invalid)?;
    let canvas = data["canvasId"].as_str().unwrap_or_default();
    let at = data["createdAt"].as_str().ok_or_else(invalid)?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    user_id(user)?;
    if !canvas.is_empty()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE user_id=? AND id=?)",
        )
        .bind(user)
        .bind(canvas)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(DbError::NotFound("投稿绑定的画布不存在".into()));
    }
    if !legacy
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM skills WHERE id=? AND owner_id=?
        AND current_version_id=? AND content_hash=? AND status=1)",
        )
        .bind(skill)
        .bind(user)
        .bind(data["versionId"].as_str())
        .bind(data["contentHash"].as_str())
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(DbError::Conflict("技能已修改，请重新准备投稿".into()));
    }
    let changed = sqlx::query(
        "INSERT INTO rs_skill_publish_plans(user_id,canvas_id,plan_id,payload,created_at)
        VALUES(?,?,?,?,?) ON CONFLICT(user_id,plan_id) DO NOTHING",
    )
    .bind(user)
    .bind(canvas)
    .bind(id)
    .bind(data.to_string())
    .bind(at)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 && !legacy {
        return Err(invalid());
    }
    if let Some(zip) = archive {
        let key = data["archiveSha256"].as_str().ok_or_else(invalid)?;
        sqlx::query(
            "INSERT INTO rs_skill_market_snapshots (user_id,archive_sha256,archive) VALUES(?,?,?)
            ON CONFLICT(user_id,archive_sha256) DO NOTHING",
        )
        .bind(user)
        .bind(key)
        .bind(zip)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn snapshot(db: &Database, user: &str, hash: &str) -> Result<Option<Vec<u8>>> {
    Ok(sqlx::query_scalar(
        "SELECT archive FROM rs_skill_market_snapshots WHERE user_id=? AND archive_sha256=?",
    )
    .bind(user_id(user)?)
    .bind(hash)
    .fetch_optional(db.pool())
    .await?)
}
pub async fn update(db: &Database, user: &str, plan: &mut Plan, endpoint: &str) -> Result<()> {
    let id = plan.data["planId"].as_str().ok_or_else(invalid)?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let body = plan.data.to_string();
    let changed=sqlx::query("UPDATE rs_skill_publish_plans SET payload=? WHERE user_id=? AND plan_id=? AND canvas_id=? AND payload=?
        AND (canvas_id='' OR EXISTS(SELECT 1 FROM canvas_projects c WHERE c.user_id=rs_skill_publish_plans.user_id AND c.id=rs_skill_publish_plans.canvas_id))")
        .bind(&body).bind(user_id(user)?).bind(id).bind(&plan.canvas).bind(&plan.original).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("投稿已更新，请重新读取".into()));
    }
    let bound = sqlx::query(
        "INSERT INTO rs_skill_market_targets(user_id,plan_id,endpoint_hash) VALUES (?,?,?)
        ON CONFLICT(user_id,plan_id) DO UPDATE SET endpoint_hash=excluded.endpoint_hash
        WHERE endpoint_hash=excluded.endpoint_hash",
    )
    .bind(user)
    .bind(id)
    .bind(endpoint)
    .execute(&mut *tx)
    .await?;
    if bound.rows_affected() != 1 {
        return Err(DbError::Forbidden("该投稿关联其他市场站点".into()));
    }
    tx.commit().await?;
    plan.original = body;
    plan.endpoint = endpoint.into();
    Ok(())
}
