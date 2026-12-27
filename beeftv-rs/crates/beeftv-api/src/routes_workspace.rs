//! 工作区启动水合与本地模型配置。

use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::State,
    routing::{get, post},
};
use beeftv_core::{AppError, model_config};
use serde::Deserialize;
use serde_json::{Value, json};

async fn workspace_bootstrap(
    State(state): State<AppState>,
    account: Option<axum::Extension<crate::access::Account>>,
    site: Option<axum::Extension<crate::routes_features::Site>>,
) -> ApiResult<Value> {
    let availability =
        crate::routes_features::availability(&state, site.as_deref(), account.as_deref()).await?;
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
            "providerCalls": availability.provider_calls,
            "backendResources": true,
            "canvasDelta": true,
            "canvasBatches": true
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
            "activeTaskLimit": state.worker.active_task_limit(),
            "resourceUploadMB": crate::routes_resources::MAX_UPLOAD_BYTES >> 20,
            "recycleBinRetentionDays": 0
        },
        "features": availability.features
    })))
}

async fn get_local_model_config(
    State(state): State<AppState>,
    pricing: Option<axum::Extension<crate::access::PricingView>>,
    system: Option<axum::Extension<crate::access::SystemModels>>,
) -> ApiResult<Value> {
    let dir = system.map_or_else(|| state.db.data_dir().to_owned(), |axum::Extension(v)| v.0);
    let stored = tokio::task::spawn_blocking(move || {
        let mut current = model_config::load(&dir)?;
        crate::routes_connection::project_catalog(&dir, &mut current.config)?;
        Ok::<_, AppError>(current)
    })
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
    system: Option<axum::Extension<crate::access::SystemModels>>,
    Json(mut req): Json<SaveModelConfigRequest>,
) -> ApiResult<Value> {
    let expected = req
        .expected_revision
        .filter(|v| *v > 0)
        .ok_or_else(|| AppError::bad_request("保存配置前请先读取当前版本"))?;
    let dir = system.map_or_else(|| state.db.data_dir().to_owned(), |axum::Extension(v)| v.0);
    // 受管渠道仅来自服务端目录，不能回写成可由用户指定地址和凭据的自建渠道。
    if let Some(channels) = req.config.get_mut("channels").and_then(Value::as_array_mut) {
        channels.retain(|row| row["id"] != "beeftv" && row["credentialRef"] != "beeftv");
    }
    let revision =
        tokio::task::spawn_blocking(move || model_config::save(&dir, req.config, expected))
            .await
            .map_err(AppError::internal)??;
    Ok(ok(json!({ "saved": true, "revision": revision })))
}

async fn normalize_capability(Json(req): Json<Value>) -> ApiResult<Value> {
    let config = beeftv_providers::capability::normalize(&req).map_err(AppError::bad_request)?;
    Ok(ok(json!({
        "version": config["version"], "text": config["text"],
        "image": config["image"], "video": config["video"],
        "capabilityConfig": config,
    })))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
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
