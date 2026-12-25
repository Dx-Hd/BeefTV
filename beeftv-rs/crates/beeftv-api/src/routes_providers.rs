//! 模型供应商渠道加密配置路由（`/api/settings/providers`，存储于 Go 兼容表 `model_channels`）。

use crate::{default_empty_json, ok, ApiResult, AppState, DeletedPayload};
use axum::{
    extract::{Path, State},
    routing::{delete, get},
    Json, Router,
};
use beeftv_core::{crypto, AppError};
use beeftv_db::{
    models::ProviderSettingRow,
    repo::{self, UpsertProviderSettingInput},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderSettingView {
    id: String,
    provider: String,
    name: String,
    base_url: String,
    has_api_key: bool,
    has_secret_key: bool,
    default_model: String,
    extra_json: String,
    enabled: bool,
    created_at: String,
    updated_at: String,
}

impl From<ProviderSettingRow> for ProviderSettingView {
    fn from(row: ProviderSettingRow) -> Self {
        Self {
            id: row.id,
            provider: row.provider,
            name: row.name,
            base_url: row.base_url,
            has_api_key: !row.api_key_encrypted.is_empty(),
            has_secret_key: !row.secret_key_encrypted.is_empty(),
            default_model: row.default_model,
            extra_json: row.extra_json,
            enabled: row.enabled,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertProviderSettingRequest {
    id: Option<String>,
    provider: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    base_url: String,
    api_key: Option<String>,
    secret_key: Option<String>,
    #[serde(default)]
    default_model: String,
    #[serde(default = "default_empty_json")]
    extra_json: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

fn encrypt_optional_secret(
    data_dir: &std::path::Path,
    raw: Option<String>,
) -> Result<Option<String>, AppError> {
    match raw {
        Some(v) => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Ok(Some(String::new()))
            } else {
                let enc = crypto::encrypt(data_dir, trimmed).map_err(AppError::internal)?;
                Ok(Some(enc))
            }
        }
        None => Ok(None),
    }
}

async fn list_provider_settings(
    State(state): State<AppState>,
) -> ApiResult<Vec<ProviderSettingView>> {
    let rows = repo::list_provider_settings(state.db.pool(), &state.workspace_id).await?;
    Ok(ok(rows.into_iter().map(ProviderSettingView::from).collect()))
}

async fn upsert_provider_setting(
    State(state): State<AppState>,
    Json(req): Json<UpsertProviderSettingRequest>,
) -> ApiResult<ProviderSettingView> {
    let provider = req.provider.trim();
    if provider.is_empty() {
        return Err(AppError::bad_request("渠道标识 provider 不能为空").into());
    }

    let api_key_encrypted = encrypt_optional_secret(state.db.data_dir(), req.api_key)?;
    let secret_key_encrypted = encrypt_optional_secret(state.db.data_dir(), req.secret_key)?;

    let saved = repo::upsert_provider_setting(
        state.db.pool(),
        &state.workspace_id,
        UpsertProviderSettingInput {
            id: req.id,
            provider: provider.to_string(),
            name: if req.name.trim().is_empty() {
                provider.to_string()
            } else {
                req.name.trim().to_string()
            },
            base_url: req.base_url.trim().to_string(),
            api_key_encrypted,
            secret_key_encrypted,
            default_model: req.default_model.trim().to_string(),
            extra_json: req.extra_json,
            enabled: req.enabled,
        },
    )
    .await?;

    Ok(ok(ProviderSettingView::from(saved)))
}

async fn delete_provider_setting(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<DeletedPayload> {
    let deleted = repo::delete_provider_setting(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("模型渠道配置不存在").into());
    }
    Ok(ok(DeletedPayload { deleted }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/settings/providers",
            get(list_provider_settings).post(upsert_provider_setting),
        )
        .route("/settings/providers/{id}", delete(delete_provider_setting))
}
