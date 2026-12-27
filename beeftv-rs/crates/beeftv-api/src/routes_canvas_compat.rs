//! 画布兼容路由与统一操作入口：
//! - `GET/POST /api/canvas-projects`、`GET/PUT/DELETE /api/canvas-projects/{id}`
//! - `GET/POST /api/canvas-projects/{id}/history`、`GET /api/canvas-projects/{id}/history/{snapshot_id}`、`POST /api/canvas-projects/{id}/history/{snapshot_id}/restore`

use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{Path, Query, State},
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{
    DbError,
    models::{CanvasProjectRow, CanvasSnapshotRow},
    repo, repo_canvas,
};
pub(crate) mod delta;
mod drawings;
use futures::stream::Stream;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::convert::Infallible;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::BroadcastStream;
use uuid::Uuid;

pub(crate) fn canvas_write_error(err: DbError) -> crate::ApiError {
    match err {
        DbError::RevisionConflict { .. } => {
            AppError::conflict("画布已有新版本，请保留本地草稿并加载最新版本")
                .with_reason(ErrorReason::Custom("stale_revision".into()))
                .into()
        }
        other => other.into(),
    }
}

fn canvas_events_bus() -> &'static broadcast::Sender<(String, String)> {
    static BUS: OnceLock<broadcast::Sender<(String, String)>> = OnceLock::new();
    BUS.get_or_init(|| broadcast::channel(128).0)
}

pub(crate) fn notify_canvas_updated(row: &CanvasProjectRow) {
    let _ = canvas_events_bus().send((row.user_id.clone(), row.id.clone()));
}

pub(crate) fn canvas_row_to_frontend_project(row: &CanvasProjectRow) -> Value {
    let parsed: Value = serde_json::from_str(&row.payload_json).unwrap_or_else(|_| json!({}));
    let mut obj = match parsed {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    obj.insert("id".to_string(), json!(row.id));
    obj.insert("title".to_string(), json!(row.title));
    obj.insert("revision".to_string(), json!(row.revision));
    obj.insert("createdAt".to_string(), json!(row.created_at));
    obj.insert("updatedAt".to_string(), json!(row.updated_at));
    if row.project_id.is_empty() {
        // 普通画布的工作区分组不授予业务项目权限。
        obj.remove("projectId");
    } else {
        obj.insert("projectId".to_string(), json!(row.project_id));
        obj.insert("workspaceProjectId".to_string(), json!(row.project_id));
    }
    if !row.library_folder_id.is_empty() {
        obj.insert("folderId".to_string(), json!(row.library_folder_id));
    } else {
        obj.remove("folderId");
    }
    obj.entry("nodes".to_string()).or_insert_with(|| json!([]));
    obj.entry("connections".to_string())
        .or_insert_with(|| json!([]));
    obj.entry("chatSessions".to_string())
        .or_insert_with(|| json!([]));
    Value::Object(obj)
}

pub(crate) fn snapshot_row_to_summary(row: &CanvasSnapshotRow) -> Value {
    let content_updated_at = if row.content_updated_at.trim().is_empty() {
        row.created_at.as_str()
    } else {
        row.content_updated_at.as_str()
    };
    json!({
        "id": row.id,
        "canvasId": row.canvas_id,
        "canvasProjectId": row.canvas_id,
        "revision": row.revision,
        "title": row.title,
        "reason": row.reason,
        "nodeCount": row.node_count,
        "connectionCount": row.connection_count,
        "payloadBytes": row.payload_bytes,
        "createdAt": row.created_at,
        "contentUpdatedAt": content_updated_at,
    })
}

async fn list_canvas_projects_compat(
    State(state): State<AppState>,
    Query(query): Query<repo_canvas::CanvasQuery>,
) -> ApiResult<Value> {
    Ok(ok(repo_canvas::page(
        state.db.pool(),
        &state.workspace_id,
        &query,
    )
    .await?))
}

async fn get_canvas_project_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let row = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
    Ok(ok(json!({
        "project": canvas_row_to_frontend_project(&row)
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertCanvasCompatRequest {
    id: Option<String>,
    title: Option<String>,
    project: Option<Value>,
    document: Option<Value>,
    payload_json: Option<String>,
    project_id: Option<String>,
    folder_id: Option<String>,
    expected_revision: Option<i64>,
}

impl UpsertCanvasCompatRequest {
    fn unpack(mut self) -> Result<Self, AppError> {
        let mut doc = if let Some(s) = self.payload_json.take() {
            Some(
                serde_json::from_str::<Value>(&s)
                    .map_err(|_| AppError::bad_request("画布文档无效"))?,
            )
        } else {
            self.project.take().or(self.document.take())
        };
        if let Some(value) = &mut doc {
            if !value.is_object() {
                return Err(AppError::bad_request("画布文档无效"));
            }
            let field = |key: &str| value[key].as_str().map(str::to_owned);
            self.title = self.title.or_else(|| field("title"));
            self.id = self.id.or_else(|| field("id"));
            self.project_id = self.project_id.or_else(|| field("projectId"));
            if value
                .get("revision")
                .is_some_and(|v| !v.is_null() && !v.is_i64())
            {
                return Err(AppError::bad_request("画布版本无效"));
            }
            self.expected_revision = self
                .expected_revision
                .or_else(|| value["revision"].as_i64());
            if let Some(folder) = &self.folder_id {
                value["folderId"] = json!(folder);
            } else {
                self.folder_id = value["folderId"].as_str().map(str::to_owned);
            }
            self.payload_json = Some(value.to_string());
        }
        if self
            .expected_revision
            .is_some_and(|r| !(0..9_007_199_254_740_991).contains(&r))
        {
            return Err(AppError::bad_request("画布版本无效"));
        }
        Ok(self)
    }

    async fn create(
        self,
        state: &AppState,
        initial_snapshot: bool,
    ) -> Result<CanvasProjectRow, crate::ApiError> {
        let row = CanvasProjectRow {
            id: self
                .id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            user_id: state.workspace_id.clone(),
            project_id: self.project_id.unwrap_or_default(),
            library_folder_id: self.folder_id.unwrap_or_default(),
            title: self.title.unwrap_or_else(|| "未命名画布".into()),
            payload_json: self
                .payload_json
                .unwrap_or_else(|| r#"{"nodes":[],"connections":[]}"#.to_string()),
            revision: 1,
            created_at: String::new(),
            updated_at: String::new(),
        };
        Ok(repo_canvas::create(state.db.pool(), row, initial_snapshot).await?)
    }
}

async fn create_canvas_project_compat(
    State(state): State<AppState>,
    Json(req): Json<UpsertCanvasCompatRequest>,
) -> ApiResult<Value> {
    let row = req.unpack()?.create(&state, true).await?;
    notify_canvas_updated(&row);
    Ok(ok(json!({"project":canvas_row_to_frontend_project(&row)})))
}

async fn put_canvas_project_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertCanvasCompatRequest>,
) -> ApiResult<Value> {
    let mut req = req.unpack()?;
    if req.id.as_deref().is_some_and(|s| !s.is_empty() && s != id) {
        return Err(AppError::bad_request("画布标识与路径不一致").into());
    }
    let existing = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id).await?;
    let row = if let Some(old) = existing {
        if req.payload_json.is_none()
            && let Some(folder) = req.folder_id
        {
            let mut payload: Value =
                serde_json::from_str(&old.payload_json).map_err(AppError::internal)?;
            payload["folderId"] = json!(folder);
            req.payload_json = Some(payload.to_string());
        }
        repo_canvas::save(
            state.db.pool(),
            &state.workspace_id,
            &id,
            req.title,
            req.payload_json,
            req.expected_revision.or(Some(old.revision)),
            "save",
        )
        .await
        .map_err(canvas_write_error)?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?
    } else {
        if req.expected_revision.is_some_and(|r| r > 0) {
            return Err(AppError::not_found("画布已删除，请保留本地草稿").into());
        }
        req.id = Some(id);
        req.create(&state, false).await?
    };
    notify_canvas_updated(&row);
    Ok(ok(json!({"project":canvas_row_to_frontend_project(&row)})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeleteCanvasQuery {
    expected_revision: Option<i64>,
}

impl DeleteCanvasQuery {
    pub(crate) async fn delete(self, state: &AppState, id: &str) -> Result<(), crate::ApiError> {
        if self
            .expected_revision
            .is_some_and(|r| !(0..=9_007_199_254_740_991).contains(&r))
        {
            return Err(AppError::bad_request("画布版本无效").into());
        }
        if !repo::delete_canvas_project(
            state.db.pool(),
            &state.workspace_id,
            id,
            self.expected_revision,
        )
        .await
        .map_err(canvas_write_error)?
        {
            return Err(AppError::not_found("画布工程不存在").into());
        }
        Ok(())
    }
}

async fn delete_canvas_project_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteCanvasQuery>,
) -> ApiResult<Value> {
    query.delete(&state, &id).await?;
    Ok(ok(json!({ "id": id, "deleted": true })))
}

async fn list_canvas_history_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let (current_revision, rows) =
        repo_canvas::history(state.db.pool(), &state.workspace_id, &id).await?;
    let snapshots: Vec<Value> = rows.iter().map(snapshot_row_to_summary).collect();
    Ok(ok(json!({
        "snapshots": snapshots,
        "currentRevision": current_revision
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCanvasSnapshotRequest {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    title: Option<String>,
}

async fn create_canvas_history_snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<CreateCanvasSnapshotRequest>,
) -> ApiResult<Value> {
    let row = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
    let reason = if req.reason.trim().is_empty() {
        "manual"
    } else {
        req.reason.trim()
    };
    let snap = repo::create_canvas_snapshot(
        state.db.pool(),
        &state.workspace_id,
        &row.id,
        row.revision,
        req.title.unwrap_or(row.title),
        row.payload_json,
        reason,
    )
    .await?;
    Ok(ok(json!({
        "snapshot": snapshot_row_to_summary(&snap)
    })))
}

async fn get_canvas_history_snapshot(
    State(state): State<AppState>,
    Path((id, snapshot_id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let snap = repo::get_canvas_snapshot(state.db.pool(), &state.workspace_id, &id, &snapshot_id)
        .await?
        .ok_or_else(|| AppError::not_found("历史快照不存在"))?;
    let document: Value = serde_json::from_str(&snap.payload_json).map_err(AppError::internal)?;
    let updated_at = if snap.content_updated_at.trim().is_empty() {
        snap.created_at.as_str()
    } else {
        snap.content_updated_at.as_str()
    };
    let mut obj = match document.clone() {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    obj.insert("id".to_string(), json!(snap.canvas_id));
    obj.insert("title".to_string(), json!(snap.title));
    obj.insert("revision".to_string(), json!(snap.revision));
    obj.entry("createdAt".to_string())
        .or_insert_with(|| json!(snap.created_at));
    obj.insert("updatedAt".to_string(), json!(updated_at));
    obj.entry("nodes".to_string()).or_insert_with(|| json!([]));
    obj.entry("connections".to_string())
        .or_insert_with(|| json!([]));
    obj.entry("chatSessions".to_string())
        .or_insert_with(|| json!([]));
    Ok(ok(json!({
        "snapshot": snapshot_row_to_summary(&snap),
        "project": Value::Object(obj),
        "document": document
    })))
}

async fn restore_canvas_history_snapshot(
    State(state): State<AppState>,
    Path((id, snapshot_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let revision = body["revision"]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or_else(|| AppError::bad_request("请提供画布当前版本号"))?;
    let restored = repo::restore_canvas_snapshot(
        state.db.pool(),
        &state.workspace_id,
        &id,
        &snapshot_id,
        revision,
    )
    .await
    .map_err(canvas_write_error)?
    .ok_or_else(|| AppError::not_found("画布或历史快照不存在"))?;
    notify_canvas_updated(&restored);
    Ok(ok(json!({
        "project": canvas_row_to_frontend_project(&restored),
        "restoredFromSnapshotId": snapshot_id
    })))
}

async fn canvas_project_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, crate::ApiError> {
    repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?;

    let rx = canvas_events_bus().subscribe();
    let target_id = id.clone();
    let initial = futures::stream::iter(vec![Ok(Event::default().comment("connected"))]);
    let live = BroadcastStream::new(rx).filter_map(move |msg| match msg {
        Ok((owner, changed_id)) if owner == state.workspace_id && changed_id == target_id => {
            Some(Ok(Event::default()
                .event("canvas.updated")
                .data(json!({ "canvasId": target_id }).to_string())))
        }
        _ => None,
    });
    Ok(Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(25))
            .text("keep-alive"),
    ))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .merge(drawings::routes())
        .route(
            "/canvas-projects",
            get(list_canvas_projects_compat).post(create_canvas_project_compat),
        )
        .route(
            "/canvas-projects/{id}",
            get(get_canvas_project_compat)
                .put(put_canvas_project_compat)
                .patch(delta::personal)
                .delete(delete_canvas_project_compat),
        )
        .route("/canvas-projects/{id}/events", get(canvas_project_events))
        .route(
            "/canvas-projects/{id}/history",
            get(list_canvas_history_compat).post(create_canvas_history_snapshot),
        )
        .route(
            "/canvas-projects/{id}/history/{snapshot_id}",
            get(get_canvas_history_snapshot),
        )
        .route(
            "/canvas-projects/{id}/history/{snapshot_id}/restore",
            post(restore_canvas_history_snapshot),
        )
}
