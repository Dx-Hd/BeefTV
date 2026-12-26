use super::{Scope, points_actor, team_scope};
use crate::{
    ApiResult, AppState,
    access::{Account, SystemModels},
    ok, routes_connection,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::HeaderMap,
};
use beeftv_core::AppError;
use beeftv_db::{DbError, repo};
use beeftv_domain::pricing::{Kind, transcription_models};
use serde_json::{Value, json};

const KEY: &str = "team_transcription_model_catalog";

async fn existing(state: &AppState) -> Result<Option<Value>, AppError> {
    let raw = repo::get_system_setting(state.db.pool(), KEY)
        .await
        .map_err(AppError::internal)?;
    raw.map(|s| serde_json::from_str::<Value>(&s).map_err(AppError::internal))
        .transpose()
}

pub(super) async fn refresh(
    State(state): State<AppState>,
    account: Option<Extension<Account>>,
    Json(_): Json<Value>,
) -> ApiResult<Value> {
    let actor = points_actor(&state, account.as_deref())?;
    let dir = SystemModels::directory(&state);
    let previous = existing(&state).await?;
    let revision = match previous {
        Some(doc) => doc["revision"]
            .as_i64()
            .filter(|n| (1..9_007_199_254_740_991).contains(n))
            .ok_or_else(|| AppError::conflict("原转写目录版本无效"))?,
        None => 0,
    };
    let before = routes_connection::current_fingerprints(&dir)?;
    let catalog = routes_connection::refresh_catalog(&dir).await?;
    let (connection, target) = routes_connection::current_fingerprints(&dir)?;
    if before.0 != connection
        || before.1 != target
        || catalog["connectionFingerprint"] != connection
        || catalog["targetFingerprint"] != target
    {
        return Err(AppError::conflict("连接已变化，请重新刷新转写模型").into());
    }
    let models = transcription_models(&catalog);
    if models.len() > 1000 {
        return Err(AppError::bad_request("转写模型目录超出上限").into());
    }
    let doc = json!({"revision":revision+1,"connectionFingerprint":connection,"targetFingerprint":target,"models":models});
    repo::replace_setting_revision(state.db.pool(), KEY, revision, &doc.to_string(), actor)
        .await
        .map_err(|e| match e {
            DbError::Conflict(s) => AppError::conflict(s),
            other => AppError::internal(other),
        })?;
    Ok(ok(json!({"models":models})))
}

pub(super) async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(scope): Query<Scope>,
) -> ApiResult<Value> {
    team_scope(&state, &headers, &scope).await?;
    let Some(doc) = existing(&state).await? else {
        return Ok(ok(json!([])));
    };
    let Some(catalog) = routes_connection::cached_catalog(&SystemModels::directory(&state))? else {
        return Ok(ok(json!([])));
    };
    if doc["connectionFingerprint"] != catalog["connectionFingerprint"]
        || doc["targetFingerprint"] != catalog["targetFingerprint"]
    {
        return Ok(ok(json!([])));
    }
    let rates = Kind::Transcription.load(&state.db).await?;
    let valid = transcription_models(&catalog);
    let mut items = vec![];
    for model in doc["models"].as_array().into_iter().flatten() {
        if valid.iter().any(|v| v["id"] == model["id"])
            && let Some(rate) = rates["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|v| v["modelId"] == model["id"])
        {
            items.push(json!({"id":model["id"],"displayName":model["displayName"],"pointsPerMinute":rate["pointsPerMinute"]}));
        }
    }
    Ok(ok(json!(items)))
}
