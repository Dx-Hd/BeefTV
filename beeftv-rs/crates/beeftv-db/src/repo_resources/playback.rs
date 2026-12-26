use super::{DbError, RESOURCE_SELECT, ResourceRow, SqlitePool};

pub async fn playback_copies(pool: &SqlitePool, user: &str) -> Result<Vec<ResourceRow>, DbError> {
    Ok(sqlx::query_as(&format!(
        "{RESOURCE_SELECT} WHERE user_id=? AND provider='local' AND kind='video'
        AND status='ready' AND playback_status IN ('ready','failed') ORDER BY id"
    ))
    .bind(user)
    .fetch_all(pool)
    .await?)
}

pub async fn update_playback(
    pool: &SqlitePool,
    row: &ResourceRow,
    status: &str,
    key: &str,
    error: &str,
) -> Result<ResourceRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result=sqlx::query("UPDATE resources SET playback_status=?,playback_object_key=?,playback_error=?
        WHERE user_id=? AND id=? AND kind='video' AND provider='local' AND status='ready'
        AND object_key=? AND coalesce(playback_status,'none')=? AND coalesce(playback_object_key,'')=?")
        .bind(status).bind(key).bind(error).bind(&row.user_id).bind(&row.id).bind(&row.object_key)
        .bind(&row.playback_status).bind(&row.playback_object_key).execute(&mut *tx).await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("视频播放副本状态已变化".into()));
    }
    let updated = sqlx::query_as(&format!("{RESOURCE_SELECT} WHERE user_id=? AND id=?"))
        .bind(&row.user_id)
        .bind(&row.id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(updated)
}
