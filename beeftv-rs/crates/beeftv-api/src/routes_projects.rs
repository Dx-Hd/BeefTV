//! 项目（`/api/projects`）与分集/章节单元（`/api/projects/{id}/units`）HTTP 路由（对齐 Go 物理表列名）。

use crate::{ok, ApiResult, AppState, DeletedPayload, ListQuery};
use axum::{
    extract::{Path, Query, State},
    routing::{get, patch, put},
    Json, Router,
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{ProjectRow, ProjectUnitRow},
    repo::{
        self, CreateProjectInput, CreateProjectUnitInput, UpdateProjectInput,
        UpdateProjectUnitInput,
    },
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProjectRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(rename = "type", default)]
    project_type: String,
    #[serde(default)]
    aspect_ratio: String,
    #[serde(default)]
    source_type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    folder_id: String,
    #[serde(default)]
    cover_resource_id: String,
    #[serde(default)]
    style_preset_id: String,
    #[serde(default)]
    style_profile_json: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProjectRequest {
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    folder_id: Option<String>,
    cover_resource_id: Option<String>,
    style_preset_id: Option<String>,
    style_profile_json: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProjectUnitRequest {
    #[serde(default)]
    parent_id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    unit_type: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    source_text: String,
    #[serde(default)]
    position: Option<i64>,
    #[serde(default)]
    sort_order: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProjectUnitRequest {
    title: Option<String>,
    source_text: Option<String>,
    position: Option<i64>,
    sort_order: Option<i64>,
    status: Option<String>,
}

fn project_row_to_view(row: &ProjectRow) -> serde_json::Value {
    serde_json::json!({
        "id": row.id,
        "userId": row.user_id,
        "name": row.name,
        "title": row.name,
        "type": row.project_type,
        "aspectRatio": row.aspect_ratio,
        "sourceType": row.source_type,
        "description": row.description,
        "folderId": row.folder_id,
        "coverResourceId": row.cover_resource_id,
        "stylePresetId": row.style_preset_id,
        "styleProfileJson": row.style_profile_json,
        "status": row.status,
        "revision": row.revision,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "unitCount": 0,
        "canvasCount": 0,
        "assetCount": 0
    })
}

async fn list_projects(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<serde_json::Value> {
    let page_size = query.page_size.clamp(1, 200);
    let items = repo::list_projects(state.db.pool(), &state.workspace_id, page_size).await?;
    let all_canvases =
        repo::list_canvas_projects(state.db.pool(), &state.workspace_id, 500).await?;
    let mut projects = Vec::with_capacity(items.len());
    for item in &items {
        let units = repo::list_project_units(state.db.pool(), &state.workspace_id, &item.id)
            .await
            .unwrap_or_default();
        let canvas_count = all_canvases
            .iter()
            .filter(|c| c.project_id == item.id)
            .count();
        let completed_units = units.iter().filter(|u| u.status == "completed").count();
        projects.push(serde_json::json!({
            "project": project_row_to_view(item),
            "canvasCount": canvas_count,
            "assetCount": 0,
            "unitCount": units.len(),
            "completedUnitCount": completed_units
        }));
    }
    let total = projects.len();
    Ok(ok(serde_json::json!({
        "projects": projects,
        "page": 1,
        "pageSize": page_size,
        "total": total,
        "hasMore": false
    })))
}

async fn get_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    let item = repo::get_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("项目不存在"))?;
    let units = repo::list_project_units(state.db.pool(), &state.workspace_id, &id).await?;
    let all_canvases =
        repo::list_canvas_projects(state.db.pool(), &state.workspace_id, 200).await?;
    let canvases: Vec<serde_json::Value> = all_canvases
        .into_iter()
        .filter(|c| c.project_id == id)
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "projectId": c.project_id,
                "title": c.title,
                "revision": c.revision,
                "createdAt": c.created_at,
                "updatedAt": c.updated_at,
            })
        })
        .collect();
    let asset_folders =
        repo::list_library_folders(state.db.pool(), &state.workspace_id, "asset").await?;
    let mut project_view = project_row_to_view(&item);
    if let Some(obj) = project_view.as_object_mut() {
        obj.insert("unitCount".to_string(), serde_json::json!(units.len()));
        obj.insert("canvasCount".to_string(), serde_json::json!(canvases.len()));
    }
    Ok(ok(serde_json::json!({
        "project": project_view,
        "units": units,
        "canvases": canvases,
        "canvasUnitLinks": [],
        "assets": [],
        "assetFolders": asset_folders,
        "workflows": [],
        "shots": [],
        "shotRevisions": [],
        "shotArtifacts": [],
        "shotReferences": [],
        "assetCandidates": [],
        "tasks": []
    })))
}

async fn create_project(
    State(state): State<AppState>,
    Json(req): Json<CreateProjectRequest>,
) -> ApiResult<serde_json::Value> {
    let effective_name = if !req.name.trim().is_empty() {
        req.name.trim().to_string()
    } else {
        req.title.trim().to_string()
    };
    if effective_name.is_empty() {
        return Err(AppError::bad_request("项目名称不能为空").into());
    }
    let item = repo::create_project(
        state.db.pool(),
        &state.workspace_id,
        CreateProjectInput {
            name: effective_name,
            project_type: req.project_type,
            aspect_ratio: req.aspect_ratio,
            source_type: req.source_type,
            description: req.description,
            folder_id: req.folder_id,
            cover_resource_id: req.cover_resource_id,
            style_preset_id: req.style_preset_id,
            style_profile_json: req.style_profile_json,
        },
    )
    .await?;
    Ok(ok(serde_json::json!({
        "project": project_row_to_view(&item)
    })))
}

async fn update_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateProjectRequest>,
) -> ApiResult<ProjectRow> {
    let item = repo::update_project(
        state.db.pool(),
        &state.workspace_id,
        &id,
        UpdateProjectInput {
            name: req.name.or(req.title),
            description: req.description,
            folder_id: req.folder_id,
            cover_resource_id: req.cover_resource_id,
            style_preset_id: req.style_preset_id,
            style_profile_json: req.style_profile_json,
            status: req.status,
        },
    )
    .await?
    .ok_or_else(|| AppError::not_found("项目不存在"))?;
    Ok(ok(item))
}

async fn delete_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<DeletedPayload> {
    let deleted = repo::delete_project(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("项目不存在").into());
    }
    Ok(ok(DeletedPayload { deleted }))
}

async fn list_project_units(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> ApiResult<Vec<ProjectUnitRow>> {
    let _project = repo::get_project(state.db.pool(), &state.workspace_id, &project_id)
        .await?
        .ok_or_else(|| AppError::not_found("项目不存在"))?;
    let items = repo::list_project_units(state.db.pool(), &state.workspace_id, &project_id).await?;
    Ok(ok(items))
}

async fn create_project_unit(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(req): Json<CreateProjectUnitRequest>,
) -> ApiResult<ProjectUnitRow> {
    let kind = if !req.kind.trim().is_empty() {
        req.kind
    } else {
        req.unit_type
    };
    let item = repo::create_project_unit(
        state.db.pool(),
        &state.workspace_id,
        &project_id,
        CreateProjectUnitInput {
            parent_id: req.parent_id,
            kind,
            title: req.title,
            source_text: req.source_text,
            position: req.position.or(req.sort_order).unwrap_or(0),
        },
    )
    .await?;
    Ok(ok(item))
}

async fn update_project_unit(
    State(state): State<AppState>,
    Path((project_id, unit_id)): Path<(String, String)>,
    Json(req): Json<UpdateProjectUnitRequest>,
) -> ApiResult<ProjectUnitRow> {
    let item = repo::update_project_unit(
        state.db.pool(),
        &state.workspace_id,
        &project_id,
        &unit_id,
        UpdateProjectUnitInput {
            title: req.title,
            source_text: req.source_text,
            position: req.position.or(req.sort_order),
            status: req.status,
        },
    )
    .await?
    .ok_or_else(|| AppError::not_found("分集单元不存在"))?;
    Ok(ok(item))
}

async fn delete_project_unit(
    State(state): State<AppState>,
    Path((project_id, unit_id)): Path<(String, String)>,
) -> ApiResult<DeletedPayload> {
    let deleted =
        repo::delete_project_unit(state.db.pool(), &state.workspace_id, &project_id, &unit_id)
            .await?;
    if !deleted {
        return Err(AppError::not_found("分集单元不存在").into());
    }
    Ok(ok(DeletedPayload { deleted }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveProjectFolderRequest {
    #[serde(default)]
    folder_id: String,
}

async fn move_project_to_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<MoveProjectFolderRequest>,
) -> ApiResult<serde_json::Value> {
    let folder_id = req.folder_id.trim().to_string();
    let _updated = repo::update_project(
        state.db.pool(),
        &state.workspace_id,
        &id,
        UpdateProjectInput {
            name: None,
            description: None,
            folder_id: Some(folder_id.clone()),
            cover_resource_id: None,
            style_preset_id: None,
            style_profile_json: None,
            status: None,
        },
    )
    .await?
    .ok_or_else(|| AppError::not_found("项目不存在"))?;
    Ok(ok(serde_json::json!({ "id": id, "folderId": folder_id })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects", get(list_projects).post(create_project))
        .route(
            "/projects/{id}",
            get(get_project).put(update_project).delete(delete_project),
        )
        .route("/projects/{id}/folder", patch(move_project_to_folder))
        .route(
            "/projects/{id}/units",
            get(list_project_units).post(create_project_unit),
        )
        .route(
            "/projects/{id}/units/{unit_id}",
            put(update_project_unit).delete(delete_project_unit),
        )
}
