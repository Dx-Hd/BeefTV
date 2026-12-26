//! 画布兼容路由与统一操作入口：
//! - `GET/POST /api/canvas-projects`、`GET/PUT/DELETE /api/canvas-projects/{id}`
//! - `GET/POST /api/canvas-projects/{id}/history`、`GET /api/canvas-projects/{id}/history/{snapshot_id}`、`POST /api/canvas-projects/{id}/history/{snapshot_id}/restore`
//! - `POST /api/ops/{op}`（未知操作返回 501 Not Implemented，杜绝假成功）

use crate::{ok, ApiResult, AppState, ListQuery};
use axum::{
    extract::{Path, Query, State},
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
    Json, Router,
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{
    models::{CanvasProjectRow, CanvasSnapshotRow},
    repo, DbError,
};
use chrono::{DateTime, Utc};
use futures::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::convert::Infallible;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt as _;
use uuid::Uuid;

pub(crate) fn canvas_write_error(err: DbError) -> crate::ApiError {
    match err {
        DbError::RevisionConflict { .. } => AppError::conflict(
            "画布已有新版本，请保留本地草稿并加载最新版本",
        )
        .with_reason(ErrorReason::Custom("stale_revision".into()))
        .into(),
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

fn snapshot_counts(payload_json: &str) -> (i64, i64) {
    let parsed: Value = serde_json::from_str(payload_json).unwrap_or_else(|_| json!({}));
    let nodes = parsed
        .get("nodes")
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as i64;
    let conns = parsed
        .get("connections")
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as i64;
    (nodes, conns)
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
        obj.remove("workspaceProjectId");
        obj.remove("projectId");
    } else {
        obj.insert("projectId".to_string(), json!(row.project_id));
        obj.insert("workspaceProjectId".to_string(), json!(row.project_id));
    }
    if !row.library_folder_id.is_empty() {
        obj.insert("folderId".to_string(), json!(row.library_folder_id));
    }
    obj.entry("nodes".to_string()).or_insert_with(|| json!([]));
    obj.entry("connections".to_string())
        .or_insert_with(|| json!([]));
    obj.entry("chatSessions".to_string())
        .or_insert_with(|| json!([]));
    Value::Object(obj)
}

fn canvas_row_to_summary(row: &CanvasProjectRow) -> Value {
    let parsed: Value = serde_json::from_str(&row.payload_json).unwrap_or_else(|_| json!({}));
    let nodes = parsed
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let preview_nodes: Vec<Value> = nodes.iter().take(6).cloned().collect();
    json!({
        "id": row.id,
        "projectId": if row.project_id.is_empty() { Value::Null } else { json!(row.project_id) },
        "workspaceProjectId": if row.project_id.is_empty() { Value::Null } else { json!(row.project_id) },
        "folderId": if row.library_folder_id.is_empty() { Value::Null } else { json!(row.library_folder_id) },
        "title": row.title,
        "revision": row.revision,
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "nodeCount": nodes.len(),
        "previewNodes": preview_nodes,
    })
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

pub(crate) async fn record_canvas_snapshot_best_effort(
    state: &AppState,
    row: &CanvasProjectRow,
    reason: &str,
) {
    let is_auto = matches!(reason, "save" | "commit" | "node.update");
    if is_auto
        && let Ok(existing) =
            repo::list_canvas_snapshots(state.db.pool(), &state.workspace_id, &row.id, 1).await
        && let Some(latest) = existing.first()
    {
        if latest.payload_json == row.payload_json && latest.title == row.title {
            return;
        }
        let latest_is_auto = matches!(
            latest.reason.as_str(),
            "save" | "commit" | "auto" | "automatic" | "node.update"
        );
        if latest_is_auto {
            let (node_count, conn_count) = snapshot_counts(&row.payload_json);
            if latest.node_count == node_count
                && latest.connection_count == conn_count
                && let Ok(ts) = DateTime::parse_from_rfc3339(&latest.created_at)
                && Utc::now().signed_duration_since(ts.with_timezone(&Utc))
                    < chrono::Duration::seconds(60)
            {
                return;
            }
        }
    }
    let _ = repo::create_canvas_snapshot(
        state.db.pool(),
        &state.workspace_id,
        &row.id,
        row.revision,
        row.title.clone(),
        row.payload_json.clone(),
        reason,
    )
    .await;
}

async fn list_canvas_projects_compat(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Value> {
    let page_size = query.page_size.clamp(1, 200);
    let rows = repo::list_canvas_projects(state.db.pool(), &state.workspace_id, page_size).await?;
    let filtered: Vec<&CanvasProjectRow> = rows
        .iter()
        .filter(|r| match query.project_id.as_deref() {
            Some(pid) if !pid.trim().is_empty() => r.project_id == pid.trim(),
            _ => true,
        })
        .collect();
    let total = filtered.len();
    let projects: Vec<Value> = filtered.into_iter().map(canvas_row_to_summary).collect();
    Ok(ok(json!({
        "projects": projects,
        "page": 1,
        "pageSize": page_size,
        "total": total,
        "hasMore": false
    })))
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

async fn create_canvas_project_compat(
    State(state): State<AppState>,
    Json(req): Json<UpsertCanvasCompatRequest>,
) -> ApiResult<Value> {
    let doc = req.project.or(req.document);
    let title = req
        .title
        .or_else(|| {
            doc.as_ref()
                .and_then(|d| d.get("title"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "未命名画布".to_string());
    let payload_json = req
        .payload_json
        .or_else(|| doc.as_ref().and_then(|d| serde_json::to_string(d).ok()))
        .unwrap_or_else(|| r#"{"nodes":[],"connections":[]}"#.to_string());
    let project_id = req
        .project_id
        .or_else(|| {
            doc.as_ref()
                .and_then(|d| d.get("projectId").or_else(|| d.get("workspaceProjectId")))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_default();
    let folder_id = req.folder_id.unwrap_or_default();

    let row = repo::create_canvas_project(
        state.db.pool(),
        &state.workspace_id,
        req.id,
        title,
        payload_json,
        project_id,
        folder_id,
    )
    .await?;
    record_canvas_snapshot_best_effort(&state, &row, "create").await;
    Ok(ok(json!({
        "project": canvas_row_to_frontend_project(&row)
    })))
}

async fn put_canvas_project_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertCanvasCompatRequest>,
) -> ApiResult<Value> {
    let doc = req.project.or(req.document);
    let revision = req.expected_revision.or_else(|| doc.as_ref()?.get("revision")?.as_i64());
    let title = req.title.or_else(|| {
        doc.as_ref()
            .and_then(|d| d.get("title"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
    });
    let payload_json = req
        .payload_json
        .or_else(|| doc.as_ref().and_then(|d| serde_json::to_string(d).ok()));

    let existing = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id).await?;
    let row = if existing.is_some() {
        repo::update_canvas_project(
            state.db.pool(),
            &state.workspace_id,
            &id,
            title,
            payload_json,
            revision,
        )
        .await.map_err(canvas_write_error)?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?
    } else {
        if revision.is_some_and(|value| value > 0) {
            return Err(AppError::not_found("画布已删除，请保留本地草稿").into());
        }
        repo::create_canvas_project(
            state.db.pool(),
            &state.workspace_id,
            Some(id),
            title.unwrap_or_else(|| "未命名画布".to_string()),
            payload_json.unwrap_or_else(|| r#"{"nodes":[],"connections":[]}"#.to_string()),
            req.project_id.or_else(|| {
                let doc = doc.as_ref()?;
                doc.get("projectId").or_else(|| doc.get("workspaceProjectId"))?.as_str().map(str::to_owned)
            }).unwrap_or_default(),
            req.folder_id.unwrap_or_default(),
        )
        .await?
    };

    record_canvas_snapshot_best_effort(&state, &row, "save").await;
    notify_canvas_updated(&row);
    Ok(ok(json!({
        "project": canvas_row_to_frontend_project(&row)
    })))
}

async fn delete_canvas_project_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let deleted = repo::delete_canvas_project(state.db.pool(), &state.workspace_id, &id).await?;
    if !deleted {
        return Err(AppError::not_found("画布工程不存在").into());
    }
    Ok(ok(json!({ "id": id, "deleted": true })))
}

async fn list_canvas_history_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let current_revision = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &id)
        .await?
        .map(|r| r.revision)
        .unwrap_or(0);
    let rows = repo::list_canvas_snapshots(state.db.pool(), &state.workspace_id, &id, 50).await?;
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
    let document: Value = serde_json::from_str(&snap.payload_json).unwrap_or_else(|_| json!({}));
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
    obj.insert("createdAt".to_string(), json!(snap.created_at));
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
    let revision = body["revision"].as_i64().filter(|v| *v > 0)
        .ok_or_else(|| AppError::bad_request("请提供画布当前版本号"))?;
    let restored =
        repo::restore_canvas_snapshot(state.db.pool(), &state.workspace_id, &id, &snapshot_id, revision)
            .await.map_err(canvas_write_error)?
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
        Ok((owner, changed_id)) if owner == state.workspace_id && changed_id == target_id => Some(Ok(Event::default()
            .event("canvas.updated")
            .data(json!({ "canvasId": target_id }).to_string()))),
        _ => None,
    });
    Ok(Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(25))
            .text("keep-alive"),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceOperationRequest {
    #[serde(default)]
    op_id: Option<String>,
    #[serde(default)]
    params: Value,
}

async fn list_external_writes() -> ApiResult<Value> {
    Ok(ok(json!({
        "writes": [],
        "items": []
    })))
}

fn require_canvas_id(params: &Value) -> Result<String, AppError> {
    params
        .get("canvasId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| AppError::bad_request("缺少 params.canvasId"))
}

fn expected_revision_from(params: &Value) -> Option<i64> {
    params
        .get("expectedRevision")
        .and_then(Value::as_i64)
        .filter(|r| *r > 0)
}

async fn execute_workspace_op(
    State(state): State<AppState>,
    Path(op): Path<String>,
    Json(req): Json<WorkspaceOperationRequest>,
) -> ApiResult<Value> {
    let op_id = req.op_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    match op.as_str() {
        "canvas.task.bind" => {
            crate::routes_task_bind::op_canvas_task_bind(&state, op_id, &req.params).await
        }
        "canvas.document.commit" => {
            let canvas_id = require_canvas_id(&req.params)?;
            let expected_revision = req.params["expectedRevision"].as_i64()
                .filter(|v| *v >= 0)
                .ok_or_else(|| AppError::bad_request("请提供画布当前版本号"))?;
            let doc = req
                .params
                .get("document")
                .filter(|value| value.is_object())
                .ok_or_else(|| AppError::bad_request("请提供画布文档"))?;
            let title = doc
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("未命名画布")
                .to_string();
            let project_id = doc
                .get("projectId")
                .or_else(|| doc.get("workspaceProjectId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let folder_id = doc
                .get("folderId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let payload_json = doc.to_string();

            let existing =
                repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id).await?;
            let saved = if existing.is_some() {
                repo::update_canvas_project(
                    state.db.pool(),
                    &state.workspace_id,
                    &canvas_id,
                    Some(title),
                    Some(payload_json),
                    Some(expected_revision),
                )
                .await.map_err(canvas_write_error)?
                .ok_or_else(|| AppError::not_found("画布工程不存在"))?
            } else {
                if expected_revision > 0 {
                    return Err(AppError::not_found("画布已删除，请保留本地草稿").into());
                }
                repo::create_canvas_project(
                    state.db.pool(),
                    &state.workspace_id,
                    Some(canvas_id),
                    title,
                    payload_json,
                    project_id,
                    folder_id,
                )
                .await?
            };

            record_canvas_snapshot_best_effort(&state, &saved, "commit").await;
            notify_canvas_updated(&saved);

            Ok(ok(json!({
                "op": op,
                "opId": op_id,
                "replayed": false,
                "revision": saved.revision,
                "caller": "manual",
                "result": {
                    "canvasId": saved.id,
                    "revision": saved.revision,
                    "title": saved.title,
                    "updatedAt": saved.updated_at
                }
            })))
        }
        "canvas.node.create" => {
            let canvas_id = require_canvas_id(&req.params)?;
            let expected_revision = expected_revision_from(&req.params);
            let existing = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id)
                .await?
                .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
            let mut doc: Value = serde_json::from_str(&existing.payload_json)
                .unwrap_or_else(|_| json!({ "nodes": [], "connections": [] }));
            let mut node = req
                .params
                .get("node")
                .cloned()
                .filter(Value::is_object)
                .ok_or_else(|| AppError::bad_request("缺少 params.node 对象"))?;
            let node_id = node
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            if let Value::Object(ref mut m) = node {
                m.insert("id".to_string(), json!(node_id));
            }
            if !doc.is_object() {
                doc = json!({ "nodes": [], "connections": [] });
            }
            let nodes = doc
                .as_object_mut()
                .unwrap()
                .entry("nodes".to_string())
                .or_insert_with(|| json!([]));
            if let Value::Array(arr) = nodes {
                if arr.iter().any(|n| n.get("id").and_then(Value::as_str) == Some(&node_id)) {
                    return Err(AppError::conflict(format!("节点已存在: {node_id}")).into());
                }
                arr.push(node.clone());
            }
            let payload_json = serde_json::to_string(&doc).map_err(AppError::internal)?;
            let saved = repo::update_canvas_project(
                state.db.pool(),
                &state.workspace_id,
                &canvas_id,
                None,
                Some(payload_json),
                expected_revision.or(Some(existing.revision)),
            )
            .await?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
            record_canvas_snapshot_best_effort(&state, &saved, "node.create").await;
            notify_canvas_updated(&saved);
            Ok(ok(json!({
                "op": op,
                "opId": op_id,
                "replayed": false,
                "revision": saved.revision,
                "caller": "manual",
                "result": { "canvasId": saved.id, "node": node, "revision": saved.revision }
            })))
        }
        "canvas.node.update" => {
            let canvas_id = require_canvas_id(&req.params)?;
            let expected_revision = expected_revision_from(&req.params);
            let node_id = req
                .params
                .get("nodeId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::bad_request("缺少 params.nodeId"))?
                .to_string();
            let patch = req
                .params
                .get("patch")
                .or_else(|| req.params.get("node"))
                .and_then(Value::as_object)
                .ok_or_else(|| AppError::bad_request("缺少 params.patch 对象"))?;
            let existing = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id)
                .await?
                .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
            let mut doc: Value = serde_json::from_str(&existing.payload_json)
                .unwrap_or_else(|_| json!({ "nodes": [], "connections": [] }));
            let updated_node = {
                let nodes = doc
                    .get_mut("nodes")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| AppError::not_found("画布节点不存在"))?;
                let target = nodes
                    .iter_mut()
                    .find(|n| n.get("id").and_then(Value::as_str) == Some(&node_id))
                    .ok_or_else(|| AppError::not_found(format!("画布节点不存在: {node_id}")))?;
                if let Value::Object(map) = target {
                    for (k, v) in patch {
                        if k != "id" {
                            map.insert(k.clone(), v.clone());
                        }
                    }
                }
                target.clone()
            };
            let payload_json = serde_json::to_string(&doc).map_err(AppError::internal)?;
            let saved = repo::update_canvas_project(
                state.db.pool(),
                &state.workspace_id,
                &canvas_id,
                None,
                Some(payload_json),
                expected_revision.or(Some(existing.revision)),
            )
            .await?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
            record_canvas_snapshot_best_effort(&state, &saved, "node.update").await;
            notify_canvas_updated(&saved);
            Ok(ok(json!({
                "op": op,
                "opId": op_id,
                "replayed": false,
                "revision": saved.revision,
                "caller": "manual",
                "result": { "canvasId": saved.id, "node": updated_node, "revision": saved.revision }
            })))
        }
        "canvas.node.delete" => {
            let canvas_id = require_canvas_id(&req.params)?;
            let expected_revision = expected_revision_from(&req.params);
            let node_id = req
                .params
                .get("nodeId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::bad_request("缺少 params.nodeId"))?
                .to_string();
            let existing = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id)
                .await?
                .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
            let mut doc: Value = serde_json::from_str(&existing.payload_json)
                .unwrap_or_else(|_| json!({ "nodes": [], "connections": [] }));
            let mut removed = false;
            if let Some(nodes) = doc.get_mut("nodes").and_then(Value::as_array_mut) {
                let before = nodes.len();
                nodes.retain(|n| n.get("id").and_then(Value::as_str) != Some(&node_id));
                removed = nodes.len() < before;
            }
            if !removed {
                return Err(AppError::not_found(format!("画布节点不存在: {node_id}")).into());
            }
            if let Some(conns) = doc.get_mut("connections").and_then(Value::as_array_mut) {
                conns.retain(|c| {
                    c.get("from").and_then(Value::as_str) != Some(&node_id)
                        && c.get("to").and_then(Value::as_str) != Some(&node_id)
                        && c.get("source").and_then(Value::as_str) != Some(&node_id)
                        && c.get("target").and_then(Value::as_str) != Some(&node_id)
                });
            }
            let payload_json = serde_json::to_string(&doc).map_err(AppError::internal)?;
            let saved = repo::update_canvas_project(
                state.db.pool(),
                &state.workspace_id,
                &canvas_id,
                None,
                Some(payload_json),
                expected_revision.or(Some(existing.revision)),
            )
            .await?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
            record_canvas_snapshot_best_effort(&state, &saved, "node.delete").await;
            notify_canvas_updated(&saved);
            Ok(ok(json!({
                "op": op,
                "opId": op_id,
                "replayed": false,
                "revision": saved.revision,
                "caller": "manual",
                "result": { "canvasId": saved.id, "nodeId": node_id, "deleted": true, "revision": saved.revision }
            })))
        }
        unknown => Err(AppError::new(
            501,
            format!("Rust 后端尚未实现操作: {unknown}"),
        )
        .into()),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/canvas-projects",
            get(list_canvas_projects_compat).post(create_canvas_project_compat),
        )
        .route(
            "/canvas-projects/{id}",
            get(get_canvas_project_compat)
                .put(put_canvas_project_compat)
                .delete(delete_canvas_project_compat),
        )
        .route(
            "/canvas-projects/{id}/events",
            get(canvas_project_events),
        )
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
        .route("/ops/external-writes", get(list_external_writes))
        .route("/ops/{op}", post(execute_workspace_op))
}
