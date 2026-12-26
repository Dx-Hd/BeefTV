//! 配音档案和当前运行时的接口说明。

use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{Path, State},
    routing::{delete, get},
};
use beeftv_core::AppError;
use beeftv_db::repo::{self, CreateVoiceProfileInput};
use serde::Deserialize;
use serde_json::{Value, json};

async fn list_voice_profiles(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(ok(beeftv_db::repo_project_assets::voices(
        state.db.pool(),
        &state.workspace_id,
    )
    .await?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateVoiceProfileRequest {
    name: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    voice_key: String,
    #[serde(default)]
    voice_id: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    timbre: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    sample_resource_id: String,
}

async fn create_voice_profile(
    State(state): State<AppState>,
    Json(req): Json<CreateVoiceProfileRequest>,
) -> ApiResult<Value> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::bad_request("配音档案名称不能为空").into());
    }
    let voice_key = if !req.voice_key.trim().is_empty() {
        req.voice_key.trim().to_string()
    } else {
        req.voice_id.trim().to_string()
    };
    let timbre = if !req.timbre.trim().is_empty() {
        req.timbre.trim().to_string()
    } else {
        req.description.trim().to_string()
    };
    let profile = repo::create_voice_profile(
        state.db.pool(),
        &state.workspace_id,
        CreateVoiceProfileInput {
            name,
            provider: req.provider.trim().to_string(),
            voice_key,
            language: req.language.trim().to_string(),
            timbre,
            sample_resource_id: req.sample_resource_id.trim().to_string(),
        },
    )
    .await?;
    Ok(ok(json!({ "profile": profile })))
}

async fn delete_voice_profile(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let deleted = repo::delete_voice_profile(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("配音档案不存在").into());
    }
    Ok(ok(json!({ "id": id, "deleted": true })))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/openapi.yaml", get(crate::api_routes::openapi::yaml))
        .route(
            "/voice-profiles",
            get(list_voice_profiles).post(create_voice_profile),
        )
        .route("/voice-profiles/{id}", delete(delete_voice_profile))
}
