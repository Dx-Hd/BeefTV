//! 站点配置属于主库。外观槽位只能绑定同一工作区内已就绪的媒体。
use crate::{DbError, models::ResourceRow};
use serde_json::Value;
use sqlx::SqlitePool;

pub const SLOTS: [(&str, &str); 4] = [
    ("logo", "logoResourceId"),
    ("logo-dark", "darkLogoResourceId"),
    ("video", "authVideoResourceId"),
    ("poster", "authVideoPosterResourceId"),
];

#[derive(sqlx::FromRow)]
pub struct Setting {
    pub raw: String,
    pub updated_at: String,
    pub updated_by: String,
}
pub async fn setting(pool: &SqlitePool, key: &str) -> Result<Option<Setting>, DbError> {
    Ok(sqlx::query_as(
        "SELECT value_json raw,coalesce(CAST(updated_at AS TEXT),'') updated_at,
        coalesce(updated_by,'') updated_by FROM system_settings WHERE key=?",
    )
    .bind(key)
    .fetch_optional(pool)
    .await?)
}

pub(crate) async fn appearance_refs(
    pool: &mut sqlx::SqliteConnection,
    user: &str,
    resource: &str,
) -> Result<Vec<String>, DbError> {
    if resource.is_empty() || user.is_empty() {
        return Ok(Vec::new());
    }
    let raw: Option<String> = sqlx::query_scalar(
        "SELECT value_json FROM system_settings WHERE key='appearance' AND
        EXISTS(SELECT 1 FROM resources WHERE user_id=? AND id=?)",
    )
    .bind(user)
    .bind(resource)
    .fetch_optional(pool)
    .await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let data: Value = serde_json::from_str(&raw)
        .map_err(|_| DbError::Conflict("外观配置损坏，无法核对资源引用".into()))?;
    Ok(SLOTS
        .into_iter()
        .filter(|(_, field)| {
            data[*field]
                .as_str()
                .is_some_and(|id| id.trim() == resource)
        })
        .map(|(slot, _)| slot.to_owned())
        .collect())
}

pub async fn save_appearance(
    pool: &SqlitePool,
    workspace: &str,
    actor: &str,
    value: &Value,
    select: bool,
    hosted: bool,
    media: &[ResourceRow],
) -> Result<(), DbError> {
    if actor.trim().is_empty() || workspace.trim().is_empty() || !value.is_object() {
        return Err(DbError::Forbidden("无法确定工作区或管理员身份".into()));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if hosted {
        crate::repo_team_admin::admin_settings(&mut tx, actor).await?;
    }
    let previous = if select {
        None
    } else {
        sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM system_settings WHERE key='appearance'",
        )
        .fetch_optional(&mut *tx)
        .await?
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    };
    for (_, field) in SLOTS {
        let Some(id) = value[field].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if !select && previous.as_ref().is_none_or(|doc| doc[field] != id) {
            return Err(DbError::Forbidden(
                "当前管理员仅可保留或移除原站点资源，不能指定其他工作区的素材".into(),
            ));
        }
        let row = media
            .iter()
            .find(|row| row.id == id && row.user_id == workspace)
            .ok_or_else(|| DbError::Invalid("外观媒体未通过工作区校验".into()))?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=? AND user_id=? AND status='ready'
            AND kind=? AND mime_type=? AND object_key=? AND coalesce(e_tag,'')=? AND size=? AND coalesce(provider,'local')=?)")
            .bind(id).bind(workspace).bind(&row.kind).bind(&row.mime_type).bind(&row.object_key)
            .bind(&row.etag).bind(row.size).bind(&row.provider).fetch_one(&mut *tx).await?;
        if !valid {
            return Err(DbError::Conflict("媒体已变化，请重新选择".into()));
        }
    }
    let at = chrono::Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO system_settings(key,value_json,updated_by,created_at,updated_at) VALUES('appearance',?,?,?,?)
        ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,updated_by=excluded.updated_by,updated_at=excluded.updated_at")
        .bind(value.to_string()).bind(actor).bind(&at).bind(&at).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
