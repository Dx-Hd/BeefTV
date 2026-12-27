//! 积分预估绝不创建任务或写余额，只有定价管理入口可见 API 成本。
mod transcription;
use crate::{
    ApiResult, AppState,
    access::{Account, SystemModels},
    ok,
    routes_team_workspace::resolve_active_team_and_member,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::{AppError, model_config};
use beeftv_domain::pricing::{self, Catalog, Kind, Target};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) const RATE_PATH: &str = "/settings/{kind}";

pub(super) fn points_actor<'a>(
    state: &'a AppState,
    account: Option<&'a Account>,
) -> Result<&'a str, AppError> {
    if let Some(a) = account {
        if !a.permits("points") {
            return Err(AppError::forbidden("需要积分定价权限"));
        }
        return Ok(&a.id);
    }
    if !state.security.require_auth && !state.workspace_id.is_empty() {
        return Ok(&state.workspace_id);
    }
    Err(AppError::unauthorized("未登录"))
}

fn kind(key: &str) -> Result<Kind, AppError> {
    Kind::for_path(key).ok_or_else(|| AppError::not_found("设置项不存在"))
}

async fn current_rates(
    State(state): State<AppState>,
    account: Option<Extension<Account>>,
    Path(name): Path<String>,
) -> ApiResult<Value> {
    points_actor(&state, account.as_deref())?;
    Ok(ok(kind(&name)?.load(&state.db).await?))
}

async fn save_rates(
    State(state): State<AppState>,
    account: Option<Extension<Account>>,
    Path(name): Path<String>,
    Json(input): Json<Value>,
) -> ApiResult<Value> {
    let actor = points_actor(&state, account.as_deref())?;
    Ok(ok(kind(&name)?.save(&state.db, actor, &input).await?))
}

#[derive(Deserialize)]
struct Request {
    targets: Vec<Target>,
}

fn targets(input: Value) -> Result<Vec<Target>, AppError> {
    let r: Request =
        serde_json::from_value(input).map_err(|_| AppError::bad_request("估算参数格式无效"))?;
    if !(1..=2000).contains(&r.targets.len()) {
        return Err(AppError::bad_request("每次应估算 1 至 2000 项"));
    }
    Ok(r.targets)
}

async fn estimate(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Value> {
    Ok(ok(
        pricing::estimate(&state.db, &targets(body)?, false).await?
    ))
}
async fn team_estimate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    resolve_active_team_and_member(&state, &headers).await?;
    Ok(ok(
        pricing::estimate(&state.db, &targets(body)?, true).await?
    ))
}
pub(crate) async fn catalog(state: &AppState) -> Result<Catalog, AppError> {
    let dir = SystemModels::directory(state);
    tokio::task::spawn_blocking(move || {
        let mut stored = model_config::load(&dir)?;
        crate::routes_connection::project_catalog(&dir, &mut stored.config)?;
        Ok(Catalog::from_config(&stored))
    })
    .await
    .map_err(AppError::internal)?
}
async fn public_prices(
    State(state): State<AppState>,
    account: Option<Extension<Account>>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    points_actor(&state, account.as_deref())?;
    let targets = targets(body)?;
    Ok(ok(pricing::reference_prices(
        &catalog(&state).await?,
        &targets,
    )?))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    team_id: Option<String>,
}

async fn team_scope(state: &AppState, headers: &HeaderMap, query: &Scope) -> Result<(), AppError> {
    let (team, _) = resolve_active_team_and_member(state, headers).await?;
    if query.team_id.as_ref().is_some_and(|id| *id != team.id) {
        return Err(AppError::forbidden("不能读取其他团队的目录"));
    }
    Ok(())
}

async fn team_rates(
    kind: Kind,
    state: AppState,
    headers: HeaderMap,
    scope: Scope,
) -> ApiResult<Value> {
    team_scope(&state, &headers, &scope).await?;
    Ok(ok(kind.public_rates(&state.db).await?))
}

async fn models(text: bool, state: AppState, headers: HeaderMap, scope: Scope) -> ApiResult<Value> {
    team_scope(&state, &headers, &scope).await?;
    let models = catalog(&state).await?.team_models(&state.db, text).await?;
    Ok(ok(models))
}

async fn generation_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    resolve_active_team_and_member(&state, &headers).await?;
    Ok(ok(json!({"batch":true,"advancedAudio":true,"advancedImage":true})))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    let mut router = crate::ApiRoutes::new()
        .route("/media-upscale/capabilities", get(|| async {
            ok(json!({"modes":pricing::upscale_modes(),"maxVideoDurationMs":300000,"cloudProcessing":true}))
        }))
        .route(RATE_PATH, get(current_rates).put(save_rates))
        .route("/settings/catalog-price-reference", post(public_prices))
        .route(
            "/settings/transcription-models/refresh",
            post(transcription::refresh),
        )
        .route("/team/transcription-models", get(transcription::list))
        .route("/points/estimate", post(estimate))
        .route("/team/points/estimate", post(team_estimate))
        .route(
            "/team/generation/capabilities",
            get(generation_capabilities),
        );
    for (path, kind) in [
        ("/team/point-rates", Kind::Video),
        ("/team/image-point-rates", Kind::Image),
        ("/team/audio-point-rates", Kind::Audio),
    ] {
        router = router.route(
            path,
            get(move |State(s), h, Query(q)| team_rates(kind, s, h, q)),
        );
    }
    for (path, text) in [("/team/models", false), ("/team/text-models", true)] {
        router = router.route(
            path,
            get(move |State(s), h, Query(q)| models(text, s, h, q)),
        );
    }
    router
}
