//! 插件目录、外观偏好（`system_settings`）、配音档案（`voice_profiles`）与连接状态兼容路由。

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
use serde_json::{json, Map, Value};

const APPEARANCE_KEY: &str = "appearance";

async fn list_plugins_compat(State(state): State<AppState>) -> ApiResult<Value> {
    let manifests = state.plugin_registry.list_manifests();
    let mut plugins = Vec::with_capacity(manifests.len());
    let mut states = Map::new();
    for m in manifests {
        plugins.push(json!({
            "manifest": {
                "apiVersion": "beeftv.plugin/v2",
                "id": m.id,
                "name": m.name,
                "version": m.version,
                "description": format!("{} ({})", m.name, m.kind),
            },
            "source": if m.builtin { "bundled" } else { "package" },
            "fileName": m.entry,
            "package": m.id,
            "sha256": "",
            "installedAt": "",
            "updatedAt": "",
            "status": "enabled",
            "management": {
                "origin": if m.builtin { "system" } else { "official" },
                "kind": "protocol",
                "activationScope": "system",
                "configurationScope": "user",
                "builtInInterface": m.builtin
            }
        }));
        states.insert(
            m.id.clone(),
            json!({
                "pluginId": m.id,
                "platformAvailable": true,
                "userEnabled": true,
                "userConfigured": true,
                "effectiveEnabled": true,
                "canToggle": true,
                "canConfigure": true
            }),
        );
    }
    Ok(ok(json!({
        "plugins": plugins,
        "states": Value::Object(states)
    })))
}

async fn plugin_status_compat(State(state): State<AppState>) -> ApiResult<Value> {
    let manifests = state.plugin_registry.list_manifests();
    let mut states = Map::new();
    for m in manifests {
        states.insert(
            m.id.clone(),
            json!({
                "pluginId": m.id,
                "platformAvailable": true,
                "userEnabled": true,
                "userConfigured": true,
                "effectiveEnabled": true,
                "canToggle": true,
                "canConfigure": true
            }),
        );
    }
    Ok(ok(json!({ "states": Value::Object(states) })))
}

async fn plugin_updates_compat(State(state): State<AppState>) -> ApiResult<Value> {
    let ids: Vec<String> = state
        .plugin_registry
        .list_manifests()
        .into_iter()
        .map(|m| m.id)
        .collect();
    Ok(ok(json!({ "updates": [], "upToDate": ids })))
}

async fn list_creation_conversations(State(state): State<AppState>) -> ApiResult<Value> {
    let sessions = repo::list_agent_sessions(state.db.pool(), &state.workspace_id, 50).await?;
    let conversations: Vec<Value> = sessions
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "canvasProjectId": if s.canvas_project_id.is_empty() { Value::Null } else { json!(s.canvas_project_id) },
                "status": s.status,
                "createdAt": s.created_at,
                "updatedAt": s.updated_at,
            })
        })
        .collect();
    Ok(ok(json!({ "conversations": conversations })))
}

async fn beeftv_connection_status() -> ApiResult<Value> {
    Ok(ok(json!({ "connected": false, "status": "disconnected" })))
}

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
    let profiles = repo::list_voice_profiles(state.db.pool(), &state.workspace_id).await?;
    Ok(ok(json!({ "profiles": profiles })))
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
        .route("/plugins", get(list_plugins_compat))
        .route("/plugins/status", get(plugin_status_compat))
        .route("/plugins/updates", get(plugin_updates_compat))
        .route("/creation-conversations", get(list_creation_conversations))
        .route("/beeftv/connection", get(beeftv_connection_status))
        .route(
            "/voice-profiles",
            get(list_voice_profiles).post(create_voice_profile),
        )
        .route("/voice-profiles/{id}", delete(delete_voice_profile))
        .route("/appearance", get(get_appearance).put(put_appearance))
}
