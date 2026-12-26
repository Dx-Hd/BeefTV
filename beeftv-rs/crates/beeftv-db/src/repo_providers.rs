//! 模型供应商渠道配置 Repository 实现（1:1 映射 Go 物理表 `model_channels`）。
//!
//! 列映射：
//! - `api_format` -> `provider`
//! - `api_key` -> `api_key_encrypted`（`enc:v1:` 密文）
//! - `secret_key` -> `secret_key_encrypted`（`enc:v1:` 密文，供 Kling JWT 等使用）
//! - `models_json` -> `default_model`（兼容裸模型名或 JSON 字符串数组首项）
//! - `headers_json` -> `extra_json`

use crate::models::ProviderSettingRow;
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

const CHANNEL_SELECT: &str = "SELECT id, user_id, \
    COALESCE(api_format, '') AS provider, \
    COALESCE(name, '') AS name, \
    COALESCE(base_url, '') AS base_url, \
    COALESCE(api_key, '') AS api_key_encrypted, \
    COALESCE(secret_key, '') AS secret_key_encrypted, \
    COALESCE(models_json, '') AS default_model, \
    COALESCE(headers_json, '{}') AS extra_json, \
    COALESCE(enabled, 1) AS enabled, \
    CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
    FROM model_channels";

fn extract_default_model(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('[')
        && let Some(inner) = trimmed
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
            .next()
    {
        return inner.trim().trim_matches('"').to_string();
    }
    trimmed.to_string()
}

fn normalize_row(mut row: ProviderSettingRow) -> ProviderSettingRow {
    row.default_model = extract_default_model(&row.default_model);
    row
}

pub async fn list_provider_settings(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<Vec<ProviderSettingRow>, DbError> {
    let sql = format!(
        "{CHANNEL_SELECT} WHERE user_id = ? AND deleted_at IS NULL ORDER BY sort_order ASC, updated_at DESC"
    );
    let rows = sqlx::query_as::<_, ProviderSettingRow>(&sql)
        .bind(user_id)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(normalize_row).collect())
}

pub async fn get_provider_setting(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<ProviderSettingRow>, DbError> {
    let sql = format!("{CHANNEL_SELECT} WHERE id = ? AND user_id = ? AND deleted_at IS NULL");
    let row = sqlx::query_as::<_, ProviderSettingRow>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(normalize_row))
}

pub async fn find_provider_setting_by_provider(
    pool: &SqlitePool,
    user_id: &str,
    provider: &str,
) -> Result<Option<ProviderSettingRow>, DbError> {
    let sql = format!(
        "{CHANNEL_SELECT} WHERE user_id = ? AND api_format = ? AND enabled = 1 AND deleted_at IS NULL \
         ORDER BY updated_at DESC LIMIT 1"
    );
    let row = sqlx::query_as::<_, ProviderSettingRow>(&sql)
        .bind(user_id)
        .bind(provider)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(normalize_row))
}

#[derive(Debug, Clone)]
pub struct UpsertProviderSettingInput {
    pub id: Option<String>,
    pub provider: String,
    pub name: String,
    pub base_url: String,
    /// 若为 `None`，更新时保留原密文；若为 `Some("")`，清空密钥。
    pub api_key_encrypted: Option<String>,
    pub secret_key_encrypted: Option<String>,
    pub default_model: String,
    pub extra_json: String,
    pub enabled: bool,
}

pub async fn upsert_provider_setting(
    pool: &SqlitePool,
    user_id: &str,
    input: UpsertProviderSettingInput,
) -> Result<ProviderSettingRow, DbError> {
    let now = now_rfc3339();
    if let Some(id) = input.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && let Some(mut existing) = get_provider_setting(pool, user_id, id).await?
    {
        if existing.provider != input.provider
            || existing.base_url.trim_end_matches('/') != input.base_url.trim_end_matches('/')
        {
            existing.api_key_encrypted.clear();
            existing.secret_key_encrypted.clear();
        }
        existing.provider = input.provider;
        existing.name = input.name;
        existing.base_url = input.base_url;
        if let Some(enc) = input.api_key_encrypted {
            existing.api_key_encrypted = enc;
        }
        if let Some(enc) = input.secret_key_encrypted {
            existing.secret_key_encrypted = enc;
        }
        existing.default_model = input.default_model;
        if !input.extra_json.trim().is_empty() {
            existing.extra_json = input.extra_json;
        }
        existing.enabled = input.enabled;
        existing.updated_at = now;

        sqlx::query(
            "UPDATE model_channels SET api_format = ?, name = ?, base_url = ?, \
             api_key = ?, secret_key = ?, models_json = ?, headers_json = ?, enabled = ?, updated_at = ? \
             WHERE id = ? AND user_id = ? AND deleted_at IS NULL",
        )
        .bind(&existing.provider)
        .bind(&existing.name)
        .bind(&existing.base_url)
        .bind(&existing.api_key_encrypted)
        .bind(&existing.secret_key_encrypted)
        .bind(&existing.default_model)
        .bind(&existing.extra_json)
        .bind(existing.enabled)
        .bind(&existing.updated_at)
        .bind(&existing.id)
        .bind(user_id)
        .execute(pool)
        .await?;

        return Ok(existing);
    }

    let row = ProviderSettingRow {
        id: input
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        user_id: user_id.to_string(),
        provider: input.provider,
        name: input.name,
        base_url: input.base_url,
        api_key_encrypted: input.api_key_encrypted.unwrap_or_default(),
        secret_key_encrypted: input.secret_key_encrypted.unwrap_or_default(),
        default_model: input.default_model,
        extra_json: if input.extra_json.trim().is_empty() {
            "{}".to_string()
        } else {
            input.extra_json
        },
        enabled: input.enabled,
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query(
        "INSERT INTO model_channels \
         (id, user_id, scope, enabled, name, public_alias, sort_order, base_url, api_key, \
          secret_key, api_format, concurrency_limit, models_json, retired_models_json, \
          headers_json, created_at, updated_at) \
         VALUES (?, ?, 'user', ?, ?, '', 0, ?, ?, ?, ?, 0, ?, '[]', ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(row.enabled)
    .bind(&row.name)
    .bind(&row.base_url)
    .bind(&row.api_key_encrypted)
    .bind(&row.secret_key_encrypted)
    .bind(&row.provider)
    .bind(&row.default_model)
    .bind(&row.extra_json)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;

    Ok(row)
}

pub async fn delete_provider_setting(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE model_channels SET deleted_at = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND deleted_at IS NULL",
    )
    .bind(&now)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}
