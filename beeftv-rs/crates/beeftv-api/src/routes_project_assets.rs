//! 个人工作区下按项目授权的素材、候选和角色接口。
use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{get, patch, post, put},
};
use beeftv_db::repo_project_assets::{self as store, Change, Filter};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    version_id: Option<String>,
}

async fn assets(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Query(q): Query<Filter>,
) -> ApiResult<Value> {
    Ok(ok(store::assets(s.db.pool(), &s.workspace_id, &p, q).await?))
}
async fn link(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    Ok(ok(
        store::link(s.db.pool(), &s.workspace_id, &p, body).await?
    ))
}
async fn change_asset(s: AppState, p: String, id: String, body: Option<Value>) -> ApiResult<Value> {
    Ok(ok(store::mutate_asset(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &id,
        body,
    )
    .await?))
}
async fn version(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    Ok(ok(store::version(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &id,
        body,
    )
    .await?))
}
async fn folders(State(s): State<AppState>, Path(p): Path<String>) -> ApiResult<Value> {
    Ok(ok(store::folders(s.db.pool(), &s.workspace_id, &p).await?))
}
async fn change_folder(
    s: AppState,
    p: String,
    id: Option<String>,
    body: Option<Value>,
) -> ApiResult<Value> {
    Ok(ok(store::mutate_folder(
        s.db.pool(),
        &s.workspace_id,
        &p,
        id.as_deref(),
        body,
    )
    .await?))
}
async fn candidates(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Query(q): Query<Filter>,
) -> ApiResult<Value> {
    Ok(ok(
        store::candidates(s.db.pool(), &s.workspace_id, &p, q).await?
    ))
}
async fn create_candidates(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    Ok(ok(store::create_candidates(
        s.db.pool(),
        &s.workspace_id,
        &p,
        body,
    )
    .await?))
}
async fn confirm(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    Ok(ok(store::confirm(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &id,
        body,
    )
    .await?))
}
async fn character(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
    Query(q): Query<Version>,
) -> ApiResult<Value> {
    Ok(ok(store::character(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &id,
        q.version_id.as_deref(),
    )
    .await?))
}
async fn edit(s: AppState, p: String, id: String, change: Change, body: Value) -> ApiResult<Value> {
    Ok(ok(store::edit_character(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &id,
        change,
        body,
    )
    .await?))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/projects/{id}/assets",
            get(assets)
                .post(link)
                .layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route(
            "/projects/{id}/assets/{asset}",
            patch(|State(s), Path((p, a)), Json(b)| change_asset(s, p, a, Some(b)))
                .delete(|State(s), Path((p, a))| change_asset(s, p, a, None))
                .layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route(
            "/projects/{id}/assets/{asset}/versions",
            post(version).layer(DefaultBodyLimit::max(256 << 10)),
        )
        .route(
            "/projects/{id}/asset-folders",
            get(folders)
                .post(|State(s), Path(p), Json(b)| change_folder(s, p, None, Some(b)))
                .layer(DefaultBodyLimit::max(32 << 10)),
        )
        .route(
            "/projects/{id}/asset-folders/{folder}",
            patch(|State(s), Path((p, f)), Json(b)| change_folder(s, p, Some(f), Some(b)))
                .delete(|State(s), Path((p, f))| change_folder(s, p, Some(f), None))
                .layer(DefaultBodyLimit::max(32 << 10)),
        )
        .route(
            "/projects/{id}/asset-candidates",
            get(candidates)
                .post(create_candidates)
                .layer(DefaultBodyLimit::max(512 << 10)),
        )
        .route(
            "/projects/{id}/asset-candidates/{candidate}/confirm",
            post(confirm).layer(DefaultBodyLimit::max(64 << 10)),
        )
        .route(
            "/projects/{id}/characters",
            post(|State(s), Path(p), Json(b)| edit(s, p, String::new(), Change::Create, b))
                .layer(DefaultBodyLimit::max(256 << 10)),
        )
        .route(
            "/projects/{id}/characters/{asset}",
            get(character)
                .patch(|State(s), Path((p, a)), Json(b)| edit(s, p, a, Change::Edit, b))
                .layer(DefaultBodyLimit::max(256 << 10)),
        )
        .route(
            "/projects/{id}/characters/{asset}/representations",
            put(|State(s), Path((p, a)), Json(b)| edit(s, p, a, Change::Images, b))
                .layer(DefaultBodyLimit::max(128 << 10)),
        )
        .route(
            "/projects/{id}/characters/{asset}/voice",
            put(|State(s), Path((p, a)), Json(b)| edit(s, p, a, Change::Bind, b))
                .delete(|State(s), Path((p, a))| edit(s, p, a, Change::Unbind, json!({})))
                .layer(DefaultBodyLimit::max(64 << 10)),
        )
}
