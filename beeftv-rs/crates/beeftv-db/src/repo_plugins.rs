//! Go v59 的插件注册表保留为同一份 JSON，平台、账号开关分别持久化。
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use std::collections::BTreeMap;
use uuid::Uuid;

pub const REGISTRY: &str = "plugin_registry";
pub const LEGACY_DISABLED: &str = "plugin_disabled_ids";

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    for statement in [
        "CREATE TABLE IF NOT EXISTS plugin_platform_states (
            plugin_id TEXT PRIMARY KEY, available NUMERIC NOT NULL, updated_by TEXT NOT NULL,
            created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE IF NOT EXISTS user_plugin_states (
            id TEXT PRIMARY KEY, user_id TEXT NOT NULL, plugin_id TEXT NOT NULL,
            enabled NUMERIC NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_user_plugin_state_user_plugin
            ON user_plugin_states(user_id, plugin_id)",
        "CREATE INDEX IF NOT EXISTS idx_user_plugin_states_plugin_id
            ON user_plugin_states(plugin_id)",
        // 单个浏览器的加载错误不应让其他账号的插件失效。
        "CREATE TABLE IF NOT EXISTS user_plugin_load_errors (
            user_id TEXT NOT NULL, plugin_id TEXT NOT NULL, revision TEXT NOT NULL,
            message TEXT NOT NULL, updated_at DATETIME NOT NULL, PRIMARY KEY(user_id,plugin_id))",
        "CREATE TABLE IF NOT EXISTS task_plugin_bindings (
            task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
            user_id TEXT NOT NULL, fingerprint TEXT NOT NULL)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// 同步图片可能没有轮询号。取回时仅读取原绑定，不能借此覆盖目标或允许重新生成。
pub async fn matches_binding(
    pool: &SqlitePool,
    user: &str,
    task: &str,
    fingerprint: &str,
) -> Result<bool, DbError> {
    if user.trim().is_empty() || task.trim().is_empty() || fingerprint.len() != 64 {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM task_plugin_bindings b JOIN tasks t ON t.id=b.task_id AND t.user_id=b.user_id
         WHERE t.id=? AND t.user_id=? AND b.fingerprint=? AND t.status='running')",
    ).bind(task).bind(user).bind(fingerprint).fetch_one(pool).await?)
}

/// 只保存协议与目标的内容摘要。已受理的原单必须同时匹配任务归属与上游回执。
pub async fn check_binding(
    pool: &SqlitePool,
    user: &str,
    task: &str,
    receipt: &str,
    fingerprint: &str,
    enabled: bool,
) -> Result<bool, DbError> {
    if user.trim().is_empty() || task.trim().is_empty() || fingerprint.len() != 64 {
        return Ok(false);
    }
    if receipt.trim().is_empty() {
        if !enabled {
            return Ok(false);
        }
        let result = sqlx::query(
            "INSERT INTO task_plugin_bindings(task_id,user_id,fingerprint)
            SELECT id,user_id,? FROM tasks WHERE id=? AND user_id=? AND status='running'
            AND coalesce(provider_request_id,'')=''
            ON CONFLICT(task_id) DO UPDATE SET fingerprint=excluded.fingerprint
            WHERE user_id=excluded.user_id",
        )
        .bind(fingerprint)
        .bind(task)
        .bind(user)
        .execute(pool)
        .await?;
        return Ok(result.rows_affected() == 1);
    }
    let binding = sqlx::query_scalar::<_, Option<String>>(
        "SELECT b.fingerprint FROM tasks t LEFT JOIN task_plugin_bindings b ON t.id=b.task_id
         WHERE t.id=? AND t.user_id=? AND t.provider_request_id=?
         AND (b.task_id IS NULL OR b.user_id=t.user_id)",
    )
    .bind(task)
    .bind(user)
    .bind(receipt)
    .fetch_optional(pool)
    .await?;
    // 升级前已受理的任务没有摘要，只允许沿用仍处于启用状态的协议。
    Ok(match binding {
        Some(Some(saved)) => saved == fingerprint,
        Some(None) => enabled,
        None => false,
    })
}

pub async fn platform(pool: &SqlitePool) -> Result<BTreeMap<String, bool>, DbError> {
    Ok(sqlx::query_as::<_, (String, bool)>(
        "SELECT plugin_id, coalesce(available,0) FROM plugin_platform_states",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect())
}

#[derive(Default)]
pub struct Personal {
    pub enabled: BTreeMap<String, bool>,
    pub errors: BTreeMap<String, (String, String)>,
}

/// 第三列为空代表用户显式停用，非空代表某一版本未能在此账号加载。
pub async fn blocked_users(
    pool: &SqlitePool,
) -> Result<Vec<(String, String, Option<String>)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT user_id,plugin_id,NULL FROM user_plugin_states WHERE enabled=0
        UNION ALL SELECT user_id,plugin_id,revision FROM user_plugin_load_errors",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn personal(pool: &SqlitePool, user: &str) -> Result<Personal, DbError> {
    let enabled = sqlx::query_as::<_, (String, bool)>(
        "SELECT plugin_id, coalesce(enabled,0) FROM user_plugin_states WHERE user_id=?",
    )
    .bind(user)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let errors = sqlx::query_as::<_, (String, String, String)>(
        "SELECT plugin_id,revision,message FROM user_plugin_load_errors WHERE user_id=?",
    )
    .bind(user)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|(id, rev, err)| (id, (rev, err)))
    .collect();
    Ok(Personal { enabled, errors })
}

pub async fn set_personal(
    pool: &SqlitePool,
    user: &str,
    plugin: &str,
    enabled: bool,
) -> Result<(), DbError> {
    if user.trim().is_empty() || plugin.trim().is_empty() {
        return Err(DbError::Invalid("缺少账号或插件 ID".into()));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO user_plugin_states(id,user_id,plugin_id,enabled,created_at,updated_at)
        VALUES(?,?,?,?,?,?) ON CONFLICT(user_id,plugin_id) DO UPDATE SET
        enabled=excluded.enabled,updated_at=excluded.updated_at",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(user)
    .bind(plugin)
    .bind(enabled)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM user_plugin_load_errors WHERE user_id=? AND plugin_id=?")
        .bind(user)
        .bind(plugin)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn report(
    pool: &SqlitePool,
    user: &str,
    plugin: &str,
    revision: &str,
    error: &str,
) -> Result<(), DbError> {
    if user.trim().is_empty() || plugin.trim().is_empty() {
        return Err(DbError::Invalid("缺少账号或插件 ID".into()));
    }
    if error.is_empty() {
        sqlx::query("DELETE FROM user_plugin_load_errors WHERE user_id=? AND plugin_id=?")
            .bind(user)
            .bind(plugin)
            .execute(pool)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO user_plugin_load_errors(user_id,plugin_id,revision,message,updated_at)
            VALUES(?,?,?,?,?) ON CONFLICT(user_id,plugin_id) DO UPDATE SET
            revision=excluded.revision,message=excluded.message,updated_at=excluded.updated_at",
        )
        .bind(user)
        .bind(plugin)
        .bind(revision)
        .bind(error)
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub struct Change<'a> {
    pub expected: Option<&'a str>,
    pub next: &'a str,
    pub actor: &'a str,
    pub switches: &'a BTreeMap<String, bool>,
    pub remove: Option<&'a str>,
    pub reset_errors: Option<&'a str>,
    pub migrated_disabled: bool,
}

pub async fn commit(pool: &SqlitePool, change: Change<'_>) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let current: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM system_settings WHERE key=?")
            .bind(REGISTRY)
            .fetch_optional(&mut *tx)
            .await?;
    if current.as_deref() != change.expected {
        return Err(DbError::Conflict("插件状态已变更，请刷新后重试".into()));
    }
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO system_settings(key,value_json,updated_by,created_at,updated_at)
        VALUES(?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,
        updated_by=excluded.updated_by,updated_at=excluded.updated_at",
    )
    .bind(REGISTRY)
    .bind(change.next)
    .bind(change.actor)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    for (id, value) in change.switches {
        sqlx::query("INSERT INTO plugin_platform_states(plugin_id,available,updated_by,created_at,updated_at)
            VALUES(?,?,?,?,?) ON CONFLICT(plugin_id) DO UPDATE SET available=excluded.available,
            updated_by=excluded.updated_by,updated_at=excluded.updated_at")
            .bind(id).bind(value).bind(change.actor).bind(&now).bind(&now)
            .execute(&mut *tx).await?;
    }
    if let Some(id) = change.remove {
        sqlx::query("DELETE FROM plugin_platform_states WHERE plugin_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM user_plugin_states WHERE plugin_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(id) = change.remove.or(change.reset_errors) {
        sqlx::query("DELETE FROM user_plugin_load_errors WHERE plugin_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if change.migrated_disabled {
        sqlx::query("DELETE FROM system_settings WHERE key=?")
            .bind(LEGACY_DISABLED)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
