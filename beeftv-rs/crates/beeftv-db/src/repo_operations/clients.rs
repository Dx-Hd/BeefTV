//! 托管站点把客户端索引放在主库，同时绑定签发账号和其不可变工作区 ID。
//! 旧版本地凭据没有站点归属，不能在公网直接使用。
use crate::DbError;
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{FromRow, Row, SqlitePool};

type Result<T> = std::result::Result<T, DbError>;

pub(super) async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('operation_clients')")
            .fetch_all(&mut *tx)
            .await?;
    for (field, ty) in [
        ("site_account_id", "TEXT NOT NULL DEFAULT ''"),
        ("last_used_at", "TEXT"),
    ] {
        if !columns.iter().any(|name| name == field) {
            sqlx::query(&format!(
                "ALTER TABLE operation_clients ADD COLUMN {field} {ty}"
            ))
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_operation_site_client ON operation_clients(id) WHERE site_account_id<>''").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn add_client(
    pool: &SqlitePool,
    user: &str,
    account: &str,
    client: &Value,
    hash: &str,
) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM operation_clients WHERE user_id=? AND site_account_id=? AND revoked_at IS NULL")
        .bind(user).bind(account).fetch_one(&mut *tx).await?;
    if count >= 100 {
        return Err(DbError::Conflict(
            "客户端数量已达上限，请先撤销不用的凭据".into(),
        ));
    }
    sqlx::query("INSERT INTO operation_clients(user_id,site_account_id,id,label,kind,mode,approval_mode,token_hash,created_at)
        VALUES (?,?,?,?,?,?,?,?,?)")
        .bind(user).bind(account).bind(client["id"].as_str()).bind(client["label"].as_str())
        .bind(client["kind"].as_str()).bind(client["mode"].as_str()).bind(client["approvalMode"].as_str())
        .bind(hash).bind(client["createdAt"].as_str()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow)]
pub struct HostedClient {
    pub user_id: String,
    pub site_account_id: String,
    pub label: String,
    pub mode: String,
    pub approval_mode: String,
}

pub async fn hosted_client(
    pool: &SqlitePool,
    id: &str,
    hash: &str,
) -> Result<Option<HostedClient>> {
    Ok(sqlx::query_as(
        "SELECT user_id,site_account_id,label,mode,approval_mode FROM operation_clients
        WHERE id=? AND token_hash=? AND site_account_id<>'' AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(hash)
    .fetch_optional(pool)
    .await?)
}

pub async fn used(pool: &SqlitePool, user: &str, account: &str, id: &str) -> Result<bool> {
    let result=sqlx::query("UPDATE operation_clients SET last_used_at=? WHERE user_id=? AND site_account_id=? AND id=? AND revoked_at IS NULL")
        .bind(Utc::now().to_rfc3339()).bind(user).bind(account).bind(id).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

pub async fn clients(
    pool: &SqlitePool,
    user: &str,
    account: &str,
    id: Option<&str>,
) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT id,label,kind,mode,approval_mode,created_at,last_used_at,
            CASE WHEN ?3 IS NOT NULL THEN token_hash END AS token_hash FROM operation_clients
        WHERE user_id=?1 AND site_account_id=?2 AND revoked_at IS NULL AND (?3 IS NULL OR id=?3) ORDER BY created_at DESC")
      .bind(user).bind(account).bind(id).fetch_all(pool).await?;
    rows.iter()
        .map(|row| {
            let s = |key: &str| row.try_get::<&str, _>(key);
            let mut item = json!({"id":s("id")?,"label":s("label")?,"kind":s("kind")?,
            "mode":s("mode")?,"approvalMode":s("approval_mode")?,"createdAt":s("created_at")?,
            "lastUsedAt":row.try_get::<Option<String>,_>("last_used_at")?});
            if id.is_some() {
                item["tokenHash"] = json!(s("token_hash")?);
            }
            Ok(item)
        })
        .collect()
}

pub async fn revoked_ids(pool: &SqlitePool, user: &str) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT id FROM operation_clients WHERE user_id=? AND site_account_id='' AND revoked_at IS NOT NULL")
        .bind(user).fetch_all(pool).await?)
}

pub async fn revoke(
    pool: &SqlitePool,
    user: &str,
    account: &str,
    id: &str,
    legacy: bool,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut count=sqlx::query("UPDATE operation_clients SET token_hash='',revoked_at=? WHERE user_id=? AND site_account_id=? AND id=? AND revoked_at IS NULL")
        .bind(&now).bind(user).bind(account).bind(id).execute(&mut *tx).await?.rows_affected();
    // 文件中存在的 Go 登记只记撤销标志，避免重新启动时再次认可旧凭据。
    if count == 0 && account.is_empty() && legacy {
        count=sqlx::query("INSERT INTO operation_clients(user_id,id,label,kind,mode,approval_mode,token_hash,created_at,revoked_at)
            VALUES(?1,?2,'','other','read-only','ask','',?3,?3) ON CONFLICT DO NOTHING")
            .bind(user).bind(id).bind(&now).execute(&mut *tx).await?.rows_affected();
    }
    if count == 0 {
        return Err(DbError::NotFound("客户端不存在或已撤销".into()));
    }
    tx.commit().await?;
    Ok(())
}
