use super::*;
use axum::routing::post;
use beeftv_db::repo_styles::{self as styles, Change, Write};
use serde::Deserialize;

async fn profiles(State(s): State<AppState>) -> ApiResult<Value> {
    Ok(ok(styles::list(s.db.pool(), &s.workspace_id).await?))
}
async fn create(State(s): State<AppState>, Json(body): Json<Write>) -> ApiResult<Value> {
    save(&s, None, body).await
}
async fn update(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Write>,
) -> ApiResult<Value> {
    save(&s, Some(&id), body).await
}
async fn save(s: &AppState, id: Option<&str>, body: Write) -> ApiResult<Value> {
    let prepared = styles::prepare(body)?;
    let _guards =
        crate::routes_resources::upload::lock_resources(s, &prepared.resource_ids()).await?;
    let row = styles::save(s.db.pool(), &s.workspace_id, id, prepared).await?;
    Ok(ok(json!({"profile":row})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Flag {
    favorite: bool,
}

async fn favorite(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(flag): Json<Flag>,
) -> ApiResult<Value> {
    styles::change(
        s.db.pool(),
        &s.workspace_id,
        &id,
        Change::Favorite(flag.favorite),
    )
    .await?;
    Ok(ok(json!({"id":id,"favorite":flag.favorite})))
}
async fn touch(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    styles::change(s.db.pool(), &s.workspace_id, &id, Change::Touch).await?;
    Ok(ok(json!({"id":id})))
}
async fn remove(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    styles::change(s.db.pool(), &s.workspace_id, &id, Change::Delete).await?;
    Ok(ok(json!({"id":id})))
}
async fn preset_favorite(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(flag): Json<Flag>,
) -> ApiResult<Value> {
    styles::preset(s.db.pool(), &s.workspace_id, &id, Some(flag.favorite)).await?;
    Ok(ok(json!({"id":id,"favorite":flag.favorite})))
}
async fn preset_used(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    styles::preset(s.db.pool(), &s.workspace_id, &id, None).await?;
    Ok(ok(json!({"id":id})))
}
pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/style-profiles", get(profiles).post(create))
        .route("/style-profiles/{id}", patch(update).delete(remove))
        .route("/style-profiles/{id}/favorite", patch(favorite))
        .route("/style-profiles/{id}/use", post(touch))
        .route("/style-presets/{id}/favorite", patch(preset_favorite))
        .route("/style-presets/{id}/use", post(preset_used))
        .layer(DefaultBodyLimit::max(1 << 20))
}
