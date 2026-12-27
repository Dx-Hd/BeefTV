//! 个人文件按物理对象计量。文档上限按工作区持久化，并在每次实际写入的事务里复核。
use crate::{
    DbError,
    models::{AssetRow, CanvasProjectRow},
    repo,
};
use serde_json::Value;
use sqlx::{SqliteConnection, SqlitePool};
const KEY: &str = "canvas_document_limit_mb";
pub const DEFAULT_MB: i64 = 64;
pub const MAX_MB: i64 = 512;
type Result<T> = std::result::Result<T, DbError>;

fn valid(value: i64) -> Result<i64> {
    if !(0..=MAX_MB).contains(&value) {
        return Err(DbError::Invalid(
            "单画布容量上限必须是 0 至 512 的整数，单位为 MB".into(),
        ));
    }
    Ok(value)
}

async fn limit_in(db: &mut SqliteConnection) -> Result<i64> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM system_settings WHERE key=?")
            .bind(KEY)
            .fetch_optional(db)
            .await?;
    match raw {
        None => Ok(DEFAULT_MB),
        Some(v) => valid(
            v.trim()
                .parse()
                .map_err(|_| DbError::Conflict("画布容量设置损坏，请重新设置".into()))?,
        ),
    }
}

pub async fn request_limit(pool: &SqlitePool) -> Result<usize> {
    let mb = limit_in(&mut *pool.acquire().await?).await?;
    let body = if mb == 0 { MAX_MB } else { mb.max(DEFAULT_MB) };
    Ok(((body + 4) << 20) as usize)
}

pub async fn set_limit(pool: &SqlitePool, user: &str, mb: i64) -> Result<i64> {
    if user.trim().is_empty() {
        return Err(DbError::Forbidden("需要有效工作区".into()));
    }
    let mb = valid(mb)?;
    repo::put_system_setting(pool, KEY, &mb.to_string(), user).await?;
    Ok(mb)
}

pub(crate) async fn check_size(db: &mut SqliteConnection, bytes: usize) -> Result<()> {
    if bytes <= 1 << 20 {
        return Ok(());
    }
    let max = limit_in(db).await?;
    if max > 0 && bytes > (max as usize) << 20 {
        return Err(DbError::CanvasTooLarge(max));
    }
    Ok(())
}

pub(crate) struct FilePolicy {
    pub stored: i64,
    pub daily: i64,
}

pub(crate) async fn file_policy(db: &mut SqliteConnection, hosted: bool) -> Result<FilePolicy> {
    if !hosted {
        return Ok(FilePolicy {
            stored: 999 << 30,
            daily: 999_999 << 20,
        });
    }
    let raw: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM system_settings WHERE key='runtime_policy'")
            .fetch_optional(db)
            .await?;
    let invalid = || DbError::Conflict("工作区文件容量配置无效".into());
    let data: Value =
        serde_json::from_str(raw.as_deref().unwrap_or("{}")).map_err(|_| invalid())?;
    if !data.is_object() || data.get("resource").is_some_and(|v| !v.is_object()) {
        return Err(invalid());
    }
    let amount = |key: &str, default: i64, max: i64| match data["resource"].get(key) {
        Some(n) => n
            .as_i64()
            .filter(|v| (1..=max).contains(v))
            .ok_or_else(invalid),
        None => Ok(default),
    };
    Ok(FilePolicy {
        stored: amount("storedFileGB", 20, 999)? << 30,
        daily: amount("dailyUploadMB", 2048, 999_999)? << 20,
    })
}

pub(crate) async fn stored_bytes(db: &mut SqliteConnection, user: &str) -> Result<i64> {
    let bytes: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(n),0) FROM
        (SELECT max(size) n FROM resources WHERE user_id=? AND status='ready'
        GROUP BY coalesce(nullif(provider,''),'local'),endpoint,bucket,object_key)",
    )
    .bind(user)
    .fetch_one(db)
    .await?;
    if bytes < 0 {
        return Err(DbError::Conflict("工作区文件用量无效".into()));
    }
    Ok(bytes)
}

pub async fn usage(pool: &SqlitePool, user: &str, hosted: bool) -> Result<(i64, i64, i64)> {
    let mut tx = pool.begin().await?;
    let bytes = stored_bytes(&mut tx, user).await?;
    let limit = limit_in(&mut tx).await?;
    let policy = file_policy(&mut tx, hosted).await?;
    tx.commit().await?;
    Ok((bytes, policy.stored, limit))
}

// 读事务见到同一版本，不能复用仅取列表首页的分页查询。
pub async fn snapshot(
    pool: &SqlitePool,
    user: &str,
) -> Result<(Vec<AssetRow>, Vec<CanvasProjectRow>)> {
    let mut tx = pool.begin().await?;
    let assets=sqlx::query_as::<_,AssetRow>(&format!("SELECT {} FROM assets a WHERE user_id=? AND trim(coalesce(payload_json,''))<>'' ORDER BY updated_at DESC,id",crate::repo_assets::FIELDS))
        .bind(user).fetch_all(&mut *tx).await?;
    let projects = sqlx::query_as::<_, CanvasProjectRow>(&format!(
        "{} WHERE user_id=? AND trim(coalesce(payload_json,''))<>'' ORDER BY updated_at DESC,id",
        crate::repo_canvas::SELECT
    ))
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if assets
        .iter()
        .map(|a| &a.payload_json)
        .chain(projects.iter().map(|c| &c.payload_json))
        .any(|v| !serde_json::from_str::<Value>(v).is_ok_and(|d| d.is_object()))
    {
        return Err(DbError::Conflict(
            "存在无法读取的素材或画布，请核对后再导出快照".into(),
        ));
    }
    Ok((assets, projects))
}
