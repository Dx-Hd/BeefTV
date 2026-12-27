//! 个人项目及章节工作区。基础信息与列表按需读取，完整制作记录由仓储聚合。
use crate::{ApiResult, AppState, ok, routes_tasks};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{delete, get, patch, post},
};
use beeftv_core::{AppError, Result};
use beeftv_db::{
    repo::{
        self, CreateProjectInput, CreateProjectUnitInput, UpdateProjectInput,
        UpdateProjectUnitInput,
    },
    repo_project_context as context,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Pagination {
    page: Option<i64>,
    page_size: Option<i64>,
    q: String,
    status: String,
    sort: String,
}
impl Pagination {
    fn params(&self, all: bool) -> Result<(i64, i64)> {
        if all && self.page.is_none() && self.page_size.is_none() {
            return Ok((1, -1));
        }
        let page = self.page.unwrap_or(1);
        let size = self.page_size.unwrap_or(if all { 50 } else { 40 });
        if page < 1 || size < 1 {
            return Err(AppError::bad_request("页码和每页数量必须是正整数"));
        }
        Ok((page, if all { size } else { size.min(100) }))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CreateRequest {
    #[serde(flatten)]
    project: CreateProjectInput,
    title: String,
    default_image_model: String,
    default_video_model: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Folder {
    folder_id: String,
}
#[derive(Deserialize)]
struct Import {
    units: Vec<CreateProjectUnitInput>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Order {
    unit_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    canvas_id: String,
    unit_id: String,
    #[serde(default)]
    role: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipts {
    #[serde(default)]
    task_ids: String,
}

async fn list(State(s): State<AppState>, Query(q): Query<Pagination>) -> ApiResult<Value> {
    let (page, size) = q.params(true)?;
    Ok(ok(repo::project_summaries(
        s.db.pool(),
        &s.workspace_id,
        page,
        size,
        repo::ProjectListFilter {
            search: &q.q,
            status: &q.status,
            sort: &q.sort,
        },
    )
    .await?))
}

async fn detail(s: AppState, id: String, unit: Option<String>) -> ApiResult<Value> {
    let (mut data, tasks) =
        repo::production_detail(s.db.pool(), &s.workspace_id, &id, unit.as_deref()).await?;
    data["tasks"] = json!(
        tasks
            .into_iter()
            .map(routes_tasks::view)
            .collect::<Vec<_>>()
    );
    crate::routes_project_workflows::enrich_task_context(&mut data);
    Ok(ok(data))
}
async fn core(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let project = repo::get_project(s.db.pool(), &s.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("项目不存在"))?;
    Ok(ok(json!({"project":project})))
}
async fn overview(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(ok(repo::project_overview(
        s.db.pool(),
        &s.workspace_id,
        &id,
    )
    .await?))
}
async fn create(State(s): State<AppState>, Json(mut req): Json<CreateRequest>) -> ApiResult<Value> {
    if req.project.name.trim().is_empty() {
        req.project.name = req.title
    }
    let project = repo::create_production_project(
        s.db.pool(),
        &s.workspace_id,
        req.project,
        &req.default_image_model,
        &req.default_video_model,
    )
    .await?;
    Ok(ok(json!({"project":project})))
}
async fn duplicate(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(ok(
        json!({"project":repo::duplicate_project(s.db.pool(),&s.workspace_id,&id).await?}),
    ))
}
async fn edit(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateProjectInput>,
) -> ApiResult<Value> {
    let project = repo::update_project(s.db.pool(), &s.workspace_id, &id, req).await?;
    Ok(ok(json!({"project":project})))
}
async fn remove(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    repo::delete_project(s.db.pool(), &s.workspace_id, &id).await?;
    Ok(ok(json!({"id":id,"deleted":true})))
}
async fn move_to_folder(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<Folder>,
) -> ApiResult<Value> {
    let project = repo::update_project(
        s.db.pool(),
        &s.workspace_id,
        &id,
        UpdateProjectInput {
            folder_id: Some(req.folder_id),
            ..Default::default()
        },
    )
    .await?;
    Ok(ok(json!({"id":id,"folderId":project.folder_id})))
}
async fn units(State(s): State<AppState>, Path(p): Path<String>) -> ApiResult<Value> {
    Ok(ok(
        repo::unit_summaries(s.db.pool(), &s.workspace_id, &p).await?
    ))
}
async fn unit(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let unit = repo::get_project_unit(s.db.pool(), &s.workspace_id, &p, &id)
        .await?
        .ok_or_else(|| AppError::not_found("章节不存在"))?;
    Ok(ok(json!({"unit":unit})))
}
async fn create_unit(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(req): Json<CreateProjectUnitInput>,
) -> ApiResult<Value> {
    let unit = repo::create_project_unit(s.db.pool(), &s.workspace_id, &p, req).await?;
    Ok(ok(json!({"unit":unit})))
}
async fn import(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(req): Json<Import>,
) -> ApiResult<Value> {
    let units = repo::import_project_units(s.db.pool(), &s.workspace_id, &p, req.units).await?;
    Ok(ok(json!({"units":units})))
}
async fn reorder(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(req): Json<Order>,
) -> ApiResult<Value> {
    repo::reorder_project_units(s.db.pool(), &s.workspace_id, &p, &req.unit_ids).await?;
    Ok(ok(json!({"unitIds":req.unit_ids})))
}
async fn edit_unit(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
    Json(req): Json<UpdateProjectUnitInput>,
) -> ApiResult<Value> {
    let unit = repo::update_project_unit(s.db.pool(), &s.workspace_id, &p, &id, req).await?;
    Ok(ok(json!({"unit":unit})))
}
async fn remove_unit(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
) -> ApiResult<Value> {
    repo::delete_project_unit(s.db.pool(), &s.workspace_id, &p, &id).await?;
    Ok(ok(json!({"id":id,"deleted":true})))
}
async fn link(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(req): Json<Link>,
) -> ApiResult<Value> {
    let link = context::link(
        s.db.pool(),
        &s.workspace_id,
        &p,
        req.canvas_id.trim(),
        req.unit_id.trim(),
        &req.role,
    )
    .await?;
    Ok(ok(json!({"link":link})))
}
async fn unlink_unit(
    State(s): State<AppState>,
    Path((p, canvas, id)): Path<(String, String, String)>,
) -> ApiResult<Value> {
    context::unlink(s.db.pool(), &s.workspace_id, &p, &canvas, Some(&id)).await?;
    Ok(ok(json!({"canvasId":canvas,"unitId":id})))
}
async fn unlink_canvas(
    State(s): State<AppState>,
    Path((p, canvas)): Path<(String, String)>,
) -> ApiResult<Value> {
    context::unlink(s.db.pool(), &s.workspace_id, &p, &canvas, None).await?;
    Ok(ok(json!({"canvasId":canvas})))
}
async fn canvases(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Query(q): Query<Pagination>,
) -> ApiResult<Value> {
    let (page, size) = q.params(false)?;
    Ok(ok(repo::project_canvases(
        s.db.pool(),
        &s.workspace_id,
        &p,
        page,
        size,
    )
    .await?))
}
async fn receipts(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Query(q): Query<Receipts>,
) -> ApiResult<Value> {
    Ok(ok(context::receipts(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &q.task_ids,
    )
    .await?))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/projects", get(list).post(create))
        .route(
            "/projects/{id}",
            get(|State(s), Path(id)| detail(s, id, None))
                .patch(edit)
                .put(edit)
                .delete(remove),
        )
        .route("/projects/{id}/duplicate", post(duplicate))
        .route("/projects/{id}/core", get(core))
        .route("/projects/{id}/overview", get(overview))
        .route("/projects/{id}/folder", patch(move_to_folder))
        .route("/projects/{id}/units", get(units).post(create_unit))
        .route(
            "/projects/{id}/units/import",
            post(import).layer(DefaultBodyLimit::max(32 << 20)),
        )
        .route("/projects/{id}/units/reorder", patch(reorder))
        .route(
            "/projects/{id}/units/{unit_id}",
            get(unit)
                .patch(edit_unit)
                .put(edit_unit)
                .delete(remove_unit),
        )
        .route(
            "/projects/{id}/units/{unit_id}/workspace",
            get(|State(s), Path((p, id))| detail(s, p, Some(id))),
        )
        .route("/projects/{id}/canvas-links", post(link))
        .route(
            "/projects/{id}/canvas-links/{canvas_id}/units/{unit_id}",
            delete(unlink_unit),
        )
        .route("/projects/{id}/canvases", get(canvases))
        .route("/projects/{id}/canvases/{canvas_id}", delete(unlink_canvas))
        .route("/projects/{id}/chapter-apply-receipts", get(receipts))
}
