//! Cloudflare R2 / S3 对象存储配置与自检路由：
//! - `GET /api/settings/reference-storage`
//! - `PUT /api/settings/reference-storage`
//! - `POST /api/settings/reference-storage/test`

use crate::{ok, ApiResult, AppState};
use axum::{
    extract::State,
    routing::{get, post},
    Json,
};
use beeftv_core::AppError;
use beeftv_media::r2::{self, PublicReferenceStorageConfig, ReferenceStorageConfig};
use beeftv_providers::client::SafeHttpClient;
use serde_json::{json, Value};

fn map_r2_err(err: r2::R2Error) -> AppError {
    match err {
        r2::R2Error::Disabled
        | r2::R2Error::InvalidConfig(_)
        | r2::R2Error::Upstream(_) => AppError::bad_request(err.to_string()),
        other => AppError::internal(other),
    }
}

async fn get_reference_storage(
    State(state): State<AppState>,
) -> ApiResult<PublicReferenceStorageConfig> {
    let cfg = r2::load_config(state.db.data_dir()).map_err(map_r2_err)?;
    Ok(ok(cfg.to_public()))
}

async fn save_reference_storage(
    State(state): State<AppState>,
    Json(input): Json<ReferenceStorageConfig>,
) -> ApiResult<PublicReferenceStorageConfig> {
    let saved = r2::save_config(state.db.data_dir(), input).map_err(map_r2_err)?;
    Ok(ok(saved))
}

async fn test_reference_storage(State(state): State<AppState>) -> ApiResult<Value> {
    let cfg = r2::load_config(state.db.data_dir()).map_err(map_r2_err)?;
    let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
    r2::test_connectivity(&client, &cfg).await.map_err(|err| {
        tracing::warn!(reason = %err, "reference storage connectivity test failed");
        map_r2_err(err)
    })?;
    Ok(ok(json!({ "tested": true })))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/settings/reference-storage",
            get(get_reference_storage).put(save_reference_storage),
        )
        .route("/settings/reference-storage/test", post(test_reference_storage))
}
