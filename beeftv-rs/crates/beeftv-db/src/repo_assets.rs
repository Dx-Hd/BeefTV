//! 素材库分页查询与汇总。所有查询仅访问所属工作区。
mod page;
mod write;
use crate::{DbError, models::AssetRow};
pub use page::{Facets, Filter, Page, page};
use serde_json::{Value, json};
use sqlx::{SqlitePool, types::Json};
pub use write::{delete_if_unchanged, move_assets_folder, upsert_asset};
pub(crate) use write::references;

pub async fn summaries(pool: &SqlitePool, user: &str) -> Result<Value, DbError> {
    // 全量摘要用于核对工作区草稿。这里不能截断，也不读取媒体正文。
    let items: Vec<Json<Value>> = sqlx::query_scalar(
        "SELECT json_object('id',id,'folderId',COALESCE(folder_id,''),'kind',COALESCE(kind,''),
        'category',COALESCE(category,'other'),'status',COALESCE(status,'draft'),
        'title',COALESCE(title,''),'createdAt',created_at,'updatedAt',updated_at)
        FROM assets WHERE user_id=? ORDER BY julianday(updated_at) DESC,updated_at DESC,id DESC",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(json!({"assets":items}))
}

pub(crate) const FIELDS:&str="a.id,a.user_id,COALESCE(a.folder_id,'') folder_id,COALESCE(a.kind,'') kind,
    COALESCE(a.category,'other') category,COALESCE(a.status,'draft') status,
    COALESCE(a.primary_version_id,'') primary_version_id,COALESCE(a.title,'') title,
    COALESCE(a.payload_json,'{}') payload_json,CAST(a.created_at AS TEXT) created_at,CAST(a.updated_at AS TEXT) updated_at";

pub async fn batch(
    pool: &SqlitePool,
    user: &str,
    ids: &[String],
) -> Result<Vec<AssetRow>, DbError> {
    if ids.len() > 100 {
        return Err(DbError::Invalid("每次最多读取 100 个素材".into()));
    }
    let clean: Vec<_> = ids.iter().map(|id| id.trim()).collect();
    if clean.iter().any(|id| id.is_empty() || id.len() > 80) {
        return Err(DbError::Invalid("素材 ID 无效".into()));
    }
    selected(&mut *pool.acquire().await?, user, &json!(clean).to_string()).await
}

async fn selected(
    db: &mut sqlx::SqliteConnection,
    user: &str,
    ids: &str,
) -> Result<Vec<AssetRow>, DbError> {
    let rows=sqlx::query_as(&format!("SELECT {FIELDS} FROM assets a JOIN
        (SELECT value,MIN(key) pos FROM json_each(?) GROUP BY value) requested ON requested.value=a.id
        WHERE a.user_id=? ORDER BY requested.pos"))
        .bind(ids).bind(user).fetch_all(db).await?;
    Ok(rows)
}
