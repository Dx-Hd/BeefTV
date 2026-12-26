//! 团队素材库按团队 ID 隔离，列表需返回全部条目供分镜表匹配。

use crate::{DbError, models::ResourceRow, repo_resources::RESOURCE_SELECT};
use chrono::Utc;
use sqlx::SqlitePool;

pub async fn media(pool: &SqlitePool, team: &str) -> Result<Vec<ResourceRow>, DbError> {
    Ok(sqlx::query_as(&format!(
        "{RESOURCE_SELECT} WHERE user_id = ? ORDER BY created_at DESC, id"
    ))
    .bind(team)
    .fetch_all(pool)
    .await?)
}

pub async fn assets(pool: &SqlitePool, team: &str) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT payload_json FROM assets WHERE user_id = ? ORDER BY updated_at DESC, id",
    )
    .bind(team)
    .fetch_all(pool)
    .await?)
}

pub async fn insert_asset(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    kind: &str,
    title: &str,
    payload: &str,
    resource_id: Option<&str>,
) -> Result<(), DbError> {
    let now = Utc::now().to_rfc3339();
    // 上传与登记分两步完成，插入时再次确认同团队的媒体仍然有效。
    let result = sqlx::query(
        "INSERT INTO assets (id, user_id, kind, category, status, title, payload_json, created_at, updated_at)
         SELECT ?, ?, ?, 'other', 'confirmed', ?, ?, ?, ?
         WHERE ? IS NULL OR EXISTS (
            SELECT 1 FROM resources WHERE user_id = ? AND id = ? AND kind = ? AND status = 'ready'
         ) ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(team)
    .bind(kind)
    .bind(title)
    .bind(payload)
    .bind(&now)
    .bind(&now)
    .bind(resource_id)
    .bind(team)
    .bind(resource_id)
    .bind(kind)
    .execute(pool)
    .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict(
            "素材已存在或关联媒体已变更，请刷新后重试".into(),
        ));
    }
    Ok(())
}

pub async fn edit_asset(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    previous: &str,
    title: &str,
    payload: &str,
) -> Result<(), DbError> {
    let result = sqlx::query(
        "UPDATE assets SET title = ?, payload_json = ?, updated_at = ?
         WHERE user_id = ? AND id = ? AND payload_json = ?",
    )
    .bind(title)
    .bind(payload)
    .bind(Utc::now().to_rfc3339())
    .bind(team)
    .bind(id)
    .bind(previous)
    .execute(pool)
    .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("素材已被其他成员修改，请重新打开".into()));
    }
    Ok(())
}
