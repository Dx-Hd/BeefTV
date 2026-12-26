//! `system_settings` 与 `voice_profiles` Repository 实现（替代平铺 `appearance.json` / `voice-profiles.json`）。

use crate::models::VoiceProfileRow;
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub async fn get_system_setting(
    pool: &SqlitePool,
    key: &str,
) -> Result<Option<String>, DbError> {
    let val: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM system_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(pool)
            .await?;
    Ok(val)
}

pub async fn put_system_setting(
    pool: &SqlitePool,
    key: &str,
    value_json: &str,
    updated_by: &str,
) -> Result<(), DbError> {
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO system_settings (key, value_json, updated_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(key) DO UPDATE SET \
         value_json = excluded.value_json, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value_json)
    .bind(updated_by)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

/// 插入与版本更新都由单条 SQLite 语句比较修订号，避免并发写覆盖。
pub async fn replace_setting_revision(
    pool: &SqlitePool,
    key: &str,
    expected: i64,
    value_json: &str,
    actor: &str,
) -> Result<(), DbError> {
    let now = now_rfc3339();
    let changed = if expected == 0 {
        sqlx::query(
            "INSERT INTO system_settings (key,value_json,updated_by,created_at,updated_at)
                     VALUES (?,?,?,?,?) ON CONFLICT(key) DO NOTHING",
        )
        .bind(key)
        .bind(value_json)
        .bind(actor)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await?
    } else {
        sqlx::query("UPDATE system_settings SET value_json=?, updated_by=?, updated_at=?
                     WHERE key=? AND json_valid(value_json) AND json_extract(value_json,'$.revision')=?")
            .bind(value_json).bind(actor).bind(&now).bind(key).bind(expected)
            .execute(pool).await?
    };
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("设置已被修改，请重新读取最新版本".into()));
    }
    Ok(())
}

pub async fn list_voice_profiles(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<Vec<VoiceProfileRow>, DbError> {
    let rows = sqlx::query_as::<_, VoiceProfileRow>(
        "SELECT id, user_id, COALESCE(name, '') AS name, \
         COALESCE(provider, '') AS provider, COALESCE(voice_key, '') AS voice_key, \
         COALESCE(language, '') AS language, COALESCE(timbre, '') AS timbre, \
         COALESCE(sample_resource_id, '') AS sample_resource_id, \
         COALESCE(compatible_models_json, '[]') AS compatible_models_json, \
         COALESCE(status, 'active') AS status, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM voice_profiles WHERE user_id = ? ORDER BY updated_at DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone)]
pub struct CreateVoiceProfileInput {
    pub name: String,
    pub provider: String,
    pub voice_key: String,
    pub language: String,
    pub timbre: String,
    pub sample_resource_id: String,
}

pub async fn create_voice_profile(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateVoiceProfileInput,
) -> Result<VoiceProfileRow, DbError> {
    let now = now_rfc3339();
    let row = VoiceProfileRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        name: input.name,
        provider: input.provider,
        voice_key: if input.voice_key.trim().is_empty() {
            Uuid::new_v4().to_string()
        } else {
            input.voice_key
        },
        language: input.language,
        timbre: input.timbre,
        sample_resource_id: input.sample_resource_id,
        compatible_models_json: "[]".to_string(),
        status: "active".to_string(),
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO voice_profiles \
         (id, user_id, name, provider, voice_key, language, timbre, sample_resource_id, \
          compatible_models_json, status, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.name)
    .bind(&row.provider)
    .bind(&row.voice_key)
    .bind(&row.language)
    .bind(&row.timbre)
    .bind(&row.sample_resource_id)
    .bind(&row.compatible_models_json)
    .bind(&row.status)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn delete_voice_profile(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<bool, DbError> {
    let res = sqlx::query("DELETE FROM voice_profiles WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}
