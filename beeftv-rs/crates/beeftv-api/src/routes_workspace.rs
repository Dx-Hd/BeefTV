//! 工作区启动水合与本地模型配置。

use crate::{ApiResult, AppState, ok};
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use beeftv_core::{AppError, model_config};
use serde::Deserialize;
use serde_json::{Value, json};

async fn workspace_bootstrap(
    State(state): State<AppState>,
    account: Option<axum::Extension<crate::access::Account>>,
) -> ApiResult<Value> {
    let ws_id = state.workspace_id.clone();
    let user = if let Some(axum::Extension(a)) = account {
        json!({"id":a.id, "username":a.login, "displayName":a.display_name,
               "role": if a.is_admin { "admin" } else { "user" }, "status":"active"})
    } else {
        json!({"id":ws_id,"username":"local","displayName":"本地创作者","role":"admin"})
    };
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
        "user": user,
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

async fn get_local_model_config(
    State(state): State<AppState>,
    pricing: Option<axum::Extension<crate::access::PricingView>>,
) -> ApiResult<Value> {
    let stored = tokio::task::spawn_blocking(move || model_config::load(state.db.data_dir()))
        .await
        .map_err(AppError::internal)??;
    let mut config = model_config::public_config(stored.config);
    if pricing.is_some() {
        let channels: Vec<Value> = config["channels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let mut fields = item.as_object()?.clone();
                fields.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "id" | "name"
                            | "models"
                            | "modelProfiles"
                            | "enabled"
                            | "scope"
                            | "pinned"
                            | "apiFormat"
                            | "interfaceType"
                    )
                });
                Some(Value::Object(fields))
            })
            .collect();
        config = json!({"channels":channels});
    }
    Ok(ok(json!({
        "config": config,
        "revision": stored.revision,
        "health": stored.health,
        "source": "builtin+local"
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveModelConfigRequest {
    config: Value,
    expected_revision: Option<i64>,
}

async fn save_local_model_config(
    State(state): State<AppState>,
    Json(req): Json<SaveModelConfigRequest>,
) -> ApiResult<Value> {
    let expected = req
        .expected_revision
        .filter(|v| *v > 0)
        .ok_or_else(|| AppError::bad_request("保存配置前请先读取当前版本"))?;
    let revision = tokio::task::spawn_blocking(move || {
        model_config::save(state.db.data_dir(), req.config, expected)
    })
    .await
    .map_err(AppError::internal)??;
    Ok(ok(json!({ "saved": true, "revision": revision })))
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
