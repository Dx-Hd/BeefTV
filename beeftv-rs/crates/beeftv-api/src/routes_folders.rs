//! 三类文件夹 CRUD 兼容路由（对接 Go 物理表 `canvas_library_folders` / `asset_folders` / `project_folders`）。

use crate::{ok, ApiResult, AppState};
use axum::{
    extract::{Path, State},
    routing::{get, put},
    Json,
};
use beeftv_core::AppError;
use beeftv_db::{models::LibraryFolderRow, repo};
use serde::Deserialize;
use serde_json::{json, Value};

fn folder_row_to_view(row: &LibraryFolderRow) -> Value {
    json!({
        "id": row.id,
        "scope": row.scope,
        "parentId": if row.parent_id.is_empty() { Value::Null } else { json!(row.parent_id) },
        "name": row.name,
        "sortOrder": row.sort_order,
        "coverResourceId": if row.cover_resource_id.is_empty() { Value::Null } else { json!(row.cover_resource_id) },
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateFolderRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    parent_id: String,
    #[serde(default)]
    sort_order: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateFolderRequest {
    name: Option<String>,
    title: Option<String>,
    parent_id: Option<String>,
    sort_order: Option<i64>,
}

async fn list_scoped_folders(state: &AppState, scope: &str) -> ApiResult<Value> {
    let rows = repo::list_library_folders(state.db.pool(), &state.workspace_id, scope).await?;
    let folders: Vec<Value> = rows.iter().map(folder_row_to_view).collect();
    Ok(ok(json!({ "folders": folders })))
}

async fn create_scoped_folder(
    state: &AppState,
    scope: &str,
    req: CreateFolderRequest,
) -> ApiResult<Value> {
    let effective_name = if !req.name.trim().is_empty() {
        req.name.trim().to_string()
    } else {
        req.title.trim().to_string()
    };
    if effective_name.is_empty() {
        return Err(AppError::bad_request("文件夹名称不能为空").into());
    }
    let row = repo::create_library_folder(
        state.db.pool(),
        &state.workspace_id,
        scope,
        effective_name,
        req.parent_id.trim().to_string(),
        req.sort_order,
    )
    .await?;
    Ok(ok(json!({ "folder": folder_row_to_view(&row) })))
}

async fn update_scoped_folder(
    state: &AppState,
    scope: &str,
    id: &str,
    req: UpdateFolderRequest,
) -> ApiResult<Value> {
    let name = req
        .name
        .or(req.title)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let row = repo::update_library_folder(
        state.db.pool(),
        &state.workspace_id,
        scope,
        id,
        name,
        req.parent_id,
        req.sort_order,
    )
    .await?
    .ok_or_else(|| AppError::not_found("文件夹不存在"))?;
    Ok(ok(json!({ "folder": folder_row_to_view(&row) })))
}

async fn delete_scoped_folder(state: &AppState, scope: &str, id: &str) -> ApiResult<Value> {
    let deleted =
        repo::delete_library_folder(state.db.pool(), &state.workspace_id, scope, id).await?;
    if !deleted {
        return Err(AppError::not_found("文件夹不存在").into());
    }
    Ok(ok(json!({ "id": id, "deleted": true })))
}

async fn list_canvas_folders(State(state): State<AppState>) -> ApiResult<Value> {
    list_scoped_folders(&state, "canvas").await
}
async fn create_canvas_folder(
    State(state): State<AppState>,
    Json(req): Json<CreateFolderRequest>,
) -> ApiResult<Value> {
    create_scoped_folder(&state, "canvas", req).await
}
async fn update_canvas_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateFolderRequest>,
) -> ApiResult<Value> {
    update_scoped_folder(&state, "canvas", &id, req).await
}
async fn delete_canvas_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    delete_scoped_folder(&state, "canvas", &id).await
}

async fn list_asset_folders(State(state): State<AppState>) -> ApiResult<Value> {
    list_scoped_folders(&state, "asset").await
}
async fn create_asset_folder(
    State(state): State<AppState>,
    Json(req): Json<CreateFolderRequest>,
) -> ApiResult<Value> {
    create_scoped_folder(&state, "asset", req).await
}
async fn update_asset_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateFolderRequest>,
) -> ApiResult<Value> {
    update_scoped_folder(&state, "asset", &id, req).await
}
async fn delete_asset_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    delete_scoped_folder(&state, "asset", &id).await
}

async fn list_project_folders(State(state): State<AppState>) -> ApiResult<Value> {
    list_scoped_folders(&state, "project").await
}
async fn create_project_folder(
    State(state): State<AppState>,
    Json(req): Json<CreateFolderRequest>,
) -> ApiResult<Value> {
    create_scoped_folder(&state, "project", req).await
}
async fn update_project_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateFolderRequest>,
) -> ApiResult<Value> {
    update_scoped_folder(&state, "project", &id, req).await
}
async fn delete_project_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    delete_scoped_folder(&state, "project", &id).await
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/canvas-folders",
            get(list_canvas_folders).post(create_canvas_folder),
        )
        .route(
            "/canvas-folders/{id}",
            put(update_canvas_folder)
                .patch(update_canvas_folder)
                .delete(delete_canvas_folder),
        )
        .route(
            "/asset-folders",
            get(list_asset_folders).post(create_asset_folder),
        )
        .route(
            "/asset-folders/{id}",
            put(update_asset_folder)
                .patch(update_asset_folder)
                .delete(delete_asset_folder),
        )
        .route(
            "/project-folders",
            get(list_project_folders).post(create_project_folder),
        )
        .route(
            "/project-folders/{id}",
            put(update_project_folder)
                .patch(update_project_folder)
                .delete(delete_project_folder),
        )
}
