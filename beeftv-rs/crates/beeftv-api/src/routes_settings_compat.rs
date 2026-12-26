//! 外观偏好（`system_settings`）、配音档案（`voice_profiles`）与连接状态兼容路由。

use crate::{ok, ApiResult, AppState};
use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
    Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::repo::{self, CreateVoiceProfileInput};
use serde::Deserialize;
use serde_json::{json, Value};

const APPEARANCE_KEY: &str = "appearance";

async fn get_appearance(State(state): State<AppState>) -> ApiResult<Value> {
    let raw = repo::get_system_setting(state.db.pool(), APPEARANCE_KEY).await?;
    let val = raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    Ok(ok(val))
}

async fn put_appearance(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> ApiResult<Value> {
    if !payload.is_object() {
        return Err(AppError::bad_request("外观配置必须是 JSON 对象").into());
    }
    let serialized = serde_json::to_string(&payload).map_err(AppError::internal)?;
    repo::put_system_setting(state.db.pool(), APPEARANCE_KEY, &serialized, &state.workspace_id)
        .await?;
    Ok(ok(payload))
}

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

const OPENAPI_YAML: &[u8] = include_bytes!("../../../../backend/internal/handler/openapi.yaml");

async fn get_openapi_yaml() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        OPENAPI_YAML,
    )
        .into_response()
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/openapi.yaml", get(get_openapi_yaml))
        .route(
            "/voice-profiles",
            get(list_voice_profiles).post(create_voice_profile),
        )
        .route("/voice-profiles/{id}", delete(delete_voice_profile))
        .route("/appearance", get(get_appearance).put(put_appearance))
}
