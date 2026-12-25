//! 原版前端 1:1 兼容工作区启动水合与本地模型配置路由（异步加锁 + 唯一临时文件原子写入）。

use crate::{ok, ApiResult, AppState};
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use beeftv_core::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::OnceLock;
use tokio::sync::Mutex;
use uuid::Uuid;

const MODEL_CONFIG_FILE: &str = "model-config.json";

static MODEL_CONFIG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn config_lock() -> &'static Mutex<()> {
    MODEL_CONFIG_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredModelConfig {
    #[serde(default = "default_revision")]
    revision: i64,
    #[serde(default = "default_ai_config")]
    config: Value,
}

fn default_revision() -> i64 {
    1
}

fn default_ai_config() -> Value {
    json!({
        "channels": [],
        "activeChannelId": "",
        "activeModelId": ""
    })
}

fn model_config_path(state: &AppState) -> PathBuf {
    state.db.data_dir().join(MODEL_CONFIG_FILE)
}

async fn load_stored_model_config(state: &AppState) -> (StoredModelConfig, &'static str) {
    let path = model_config_path(state);
    match tokio::fs::read_to_string(&path).await {
        Ok(raw) => match serde_json::from_str::<StoredModelConfig>(&raw) {
            Ok(parsed) => (parsed, "ready"),
            Err(_) => match serde_json::from_str::<Value>(&raw) {
                Ok(val) if val.is_object() => (
                    StoredModelConfig {
                        revision: 1,
                        config: val,
                    },
                    "migrated",
                ),
                _ => (
                    StoredModelConfig {
                        revision: 1,
                        config: default_ai_config(),
                    },
                    "recovered",
                ),
            },
        },
        Err(_) => (
            StoredModelConfig {
                revision: 1,
                config: default_ai_config(),
            },
            "default",
        ),
    }
}

async fn workspace_bootstrap(State(state): State<AppState>) -> ApiResult<Value> {
    let ws_id = state.workspace_id.clone();
    Ok(ok(json!({
        "contractVersion": 1,
        "profile": "local",
        "capabilities": {
            "localAssets": true,
            "providerCalls": true,
            "backendResources": true
        },
        "workspace": {
            "id": ws_id,
            "name": "本地工作区",
            "owner": "local",
            "storage": "sqlite"
        },
        "user": {
            "id": state.workspace_id,
            "username": "local",
            "displayName": "本地创作者",
            "role": "admin"
        },
        "storageMode": "local",
        "logicalModels": [],
        "runtimeLimits": {
            "maxUploadBytes": 536_870_912_u64,
            "maxCanvasProjects": 500
        },
        "features": {
            "pluginCenterEnabled": true,
            "teamWorkspaceEnabled": true,
            "agentEnabled": true
        }
    })))
}

async fn get_local_model_config(State(state): State<AppState>) -> ApiResult<Value> {
    let _guard = config_lock().lock().await;
    let (stored, health) = load_stored_model_config(&state).await;
    Ok(ok(json!({
        "config": stored.config,
        "revision": stored.revision,
        "health": health,
        "source": "builtin+local"
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveModelConfigRequest {
    config: Value,
    #[serde(default)]
    expected_revision: Option<i64>,
}

async fn save_local_model_config(
    State(state): State<AppState>,
    Json(req): Json<SaveModelConfigRequest>,
) -> ApiResult<Value> {
    let _guard = config_lock().lock().await;
    let (current, _) = load_stored_model_config(&state).await;
    if let Some(expected) = req.expected_revision
        && expected > 0
        && expected != current.revision
    {
        return Err(AppError::conflict(format!(
            "模型配置版本已更新（期望 {expected}，当前 {}），请刷新后重试",
            current.revision
        ))
        .into());
    }

    let next = StoredModelConfig {
        revision: current.revision + 1,
        config: req.config,
    };

    let path = model_config_path(&state);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(AppError::internal)?;
    }
    let tmp = path.with_file_name(format!("{MODEL_CONFIG_FILE}.{}.tmp", Uuid::new_v4()));
    let serialized = serde_json::to_string_pretty(&next).map_err(AppError::internal)?;
    tokio::fs::write(&tmp, serialized)
        .await
        .map_err(AppError::internal)?;
    if let Err(err) = tokio::fs::rename(&tmp, &path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(AppError::internal(err).into());
    }

    Ok(ok(json!({
        "saved": true,
        "revision": next.revision
    })))
}

async fn normalize_capability(Json(req): Json<Value>) -> ApiResult<Value> {
    let capability_config = req
        .get("capabilityConfig")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Ok(ok(json!({
        "capabilityConfig": capability_config
    })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/workspace/bootstrap", get(workspace_bootstrap))
        .route(
            "/workspace/model-config",
            get(get_local_model_config).put(save_local_model_config),
        )
        .route(
            "/workspace/model-config/capability",
            post(normalize_capability),
        )
}
