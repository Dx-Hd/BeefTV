//! 团队项目、画布和版本记录。项目归属只通过独立的版本化操作修改。

use crate::{
    ApiResult, AppState, ok,
    routes_canvas_compat::{canvas_write_error, notify_canvas_updated, snapshot_row_to_summary},
    routes_team_workspace::{team_admin_scope, team_scope},
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::HeaderMap,
    routing::{get, patch, post, put},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasProjectRow, CanvasSnapshotRow},
    repo::{self, CreateProjectInput},
    repo_team_canvas as team,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

fn revision(value: Option<i64>) -> Result<i64, AppError> {
    value
        .filter(|n| (1..9_007_199_254_740_991).contains(n))
        .ok_or_else(|| AppError::bad_request("请提供有效的当前版本号"))
}

fn expected(body: &Value) -> Result<i64, AppError> {
    revision(body["revision"].as_i64())
}

#[derive(Deserialize)]
struct DeleteQuery {
    revision: Option<String>,
}

impl DeleteQuery {
    fn expected(&self) -> Result<i64, AppError> {
        revision(self.revision.as_deref().and_then(|s| s.parse().ok()))
    }
}

fn project_name(body: &Value) -> Result<&str, AppError> {
    body["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 80 && !s.chars().any(char::is_control))
        .ok_or_else(|| AppError::bad_request("请输入 1 至 80 个字符的项目名称"))
}

async fn list_projects(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    Ok(ok(json!(
        team::projects(state.db.pool(), &state.workspace_id).await?
    )))
}

async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let p = repo::create_project(
        state.db.pool(),
        &state.workspace_id,
        CreateProjectInput {
            name: project_name(&body)?.to_owned(),
            project_type: "short_drama".into(),
            aspect_ratio: "16:9".into(),
            source_type: "original".into(),
            description: String::new(),
            folder_id: String::new(),
            cover_resource_id: String::new(),
            style_preset_id: String::new(),
            style_profile_json: "{}".into(),
        },
    )
    .await
    .map_err(|e| team::unique_conflict(e, "团队中已有同名项目"))?;
    Ok(ok(json!({"id": p.id, "name": p.name, "status": p.status,
                 "revision": p.revision, "canvasCount": 0})))
}

async fn rename_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    team::change_project(
        state.db.pool(),
        &state.workspace_id,
        &id,
        expected(&body)?,
        Some(project_name(&body)?),
    )
    .await?;
    Ok(ok(json!({"updated": true})))
}

async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> ApiResult<Value> {
    let state = team_admin_scope(&state, &headers).await?;
    team::change_project(
        state.db.pool(),
        &state.workspace_id,
        &id,
        q.expected()?,
        None,
    )
    .await?;
    Ok(ok(json!({"deleted": true})))
}

async fn list_canvases(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    let rows = team::canvases(state.db.pool(), &state.workspace_id).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let mut item = json!(row);
        let mut layout: Vec<Value> =
            serde_json::from_str(&row.preview_nodes).map_err(AppError::internal)?;
        // 大画布的首张素材可能在布局摘要之外。只传团队素材键，不能把个人预览链接带到成员目录。
        let has_media = |n: &Value| {
            matches!(n["type"].as_str(), Some("image" | "video"))
                && [
                    &n["metadata"]["storageKey"],
                    &n["metadata"]["videoPreview"]["storageKey"],
                ]
                .iter()
                .any(|key| key.as_str().is_some_and(|key| key.starts_with("resource:")))
        };
        if let Some(media) = row.media
            && !layout.iter().any(has_media)
            && let Some(mut candidate) = serde_json::from_str::<Vec<Value>>(&media)
                .map_err(AppError::internal)?
                .into_iter()
                .find(has_media)
            && !layout.iter().any(|n| n["id"] == candidate["id"])
        {
            candidate["metadata"] = json!({"storageKey":candidate["metadata"]["storageKey"],
                "videoPreview":{"storageKey":candidate["metadata"]["videoPreview"]["storageKey"]}});
            if !layout.is_empty() {
                layout.pop();
            }
            layout.push(candidate);
        }
        item["nodes"] = Value::Array(layout);
        items.push(item);
    }
    Ok(ok(Value::Array(items)))
}

async fn current(state: &AppState, id: &str) -> Result<CanvasProjectRow, crate::ApiError> {
    repo::get_canvas_project(state.db.pool(), &state.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("画布不存在").into())
}

async fn writable(
    state: &AppState,
    id: &str,
    body: &Value,
) -> Result<CanvasProjectRow, crate::ApiError> {
    let version = expected(body)?;
    let row = current(state, id).await?;
    if row.revision != version {
        return Err(canvas_write_error(beeftv_db::DbError::RevisionConflict {
            expected: version,
            actual: row.revision,
        }));
    }
    Ok(row)
}

fn summary(row: &CanvasProjectRow) -> Value {
    json!({"id": row.id, "title": row.title, "revision": row.revision,
           "createdAt": row.created_at, "updatedAt": row.updated_at})
}

fn read_fields(payload_json: &str) -> Result<Map<String, Value>, AppError> {
    serde_json::from_str(payload_json).map_err(AppError::internal)
}

fn document(row: &CanvasProjectRow) -> Result<Value, AppError> {
    let mut fields = read_fields(&row.payload_json)?;
    if let Value::Object(metadata) = summary(row) {
        fields.extend(metadata);
    }
    fields.remove("workspaceProjectId");
    if row.project_id.is_empty() {
        fields.remove("projectId");
    } else {
        fields.insert("projectId".into(), json!(row.project_id));
    }
    fields.entry("nodes").or_insert_with(|| json!([]));
    fields.entry("connections").or_insert_with(|| json!([]));
    Ok(Value::Object(fields))
}

fn payload(body: &mut Value) -> Result<Map<String, Value>, AppError> {
    let Some(Value::Object(mut fields)) = body.get_mut("document").map(Value::take) else {
        return Err(AppError::bad_request("请提供画布文档"));
    };
    if fields.contains_key("projectId") {
        return Err(AppError::bad_request("请使用画布归属接口修改项目"));
    }
    for key in [
        "userId",
        "teamId",
        "createdAt",
        "updatedAt",
        "remoteContentHash",
        "workspaceProjectId",
    ] {
        fields.remove(key);
    }
    Ok(fields)
}

fn take_title(fields: &mut Map<String, Value>, previous: String) -> Result<String, AppError> {
    match fields.remove("title") {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s),
        None => Ok(previous),
        _ => Err(AppError::bad_request("画布名称不能为空")),
    }
}

async fn encode_fields(
    state: &AppState,
    fields: Map<String, Value>,
) -> Result<String, crate::ApiError> {
    for key in ["nodes", "connections"] {
        if let Some(values) = fields.get(key) {
            let items = values
                .as_array()
                .ok_or_else(|| AppError::bad_request("画布节点和连线必须是数组"))?;
            let mut seen = HashSet::new();
            for item in items {
                let id = item["id"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| AppError::bad_request("画布节点和连线必须提供 ID"))?;
                if !seen.insert(id) {
                    return Err(AppError::bad_request("画布节点或连线 ID 重复").into());
                }
            }
        }
    }
    let value = Value::Object(fields);
    beeftv_db::repo_team_projects::drawings::check_resources(
        &mut *state
            .db
            .pool()
            .acquire()
            .await
            .map_err(AppError::internal)?,
        &state.workspace_id,
        &value,
    )
    .await?;
    Ok(value.to_string())
}

async fn create_canvas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let mut fields = payload(&mut body)?;
    let id = fields
        .remove("id")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| {
            !s.trim().is_empty()
                && s.trim() == s
                && !s.contains('/')
                && !s.chars().any(char::is_control)
        })
        .ok_or_else(|| AppError::bad_request("画布 ID 无效"))?;
    if fields.remove("revision") != Some(json!(0)) {
        return Err(AppError::bad_request("新画布的初始版本必须为 0").into());
    }
    let title = take_title(&mut fields, "未命名画布".into())?;
    fields.entry("nodes").or_insert_with(|| json!([]));
    fields.entry("connections").or_insert_with(|| json!([]));
    beeftv_db::repo_team_art::validate_nodes(None, &fields["nodes"])?;
    let data = encode_fields(&state, fields).await?;
    let row = repo::create_canvas_project(
        state.db.pool(),
        &state.workspace_id,
        Some(id),
        title,
        data,
        String::new(),
        String::new(),
    )
    .await
    .map_err(|e| team::unique_conflict(e, "画布 ID 已存在，请刷新核对"))?;
    Ok(ok(summary(&row)))
}

async fn get_canvas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    Ok(ok(document(&current(&state, &id).await?)?))
}

async fn get_revision(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    let revision = team::canvas_revision(state.db.pool(), &state.workspace_id, &id).await?;
    Ok(ok(json!({"revision": revision})))
}

async fn save_canvas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut body): Json<Value>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let mut row = writable(&state, &id, &body).await?;
    let mut patch = payload(&mut body)?;
    // 重命名只发送 title，不应清空节点、时间线或未来新增的文档字段。
    for key in ["id", "revision", "viewport"] {
        patch.remove(key);
    }
    if patch.is_empty() {
        return Err(AppError::bad_request("没有可保存的画布内容").into());
    }
    let mut fields = read_fields(&row.payload_json)?;
    fields.extend(patch);
    row.title = take_title(&mut fields, row.title)?;
    row.payload_json = encode_fields(&state, fields).await?;
    let saved = team::save_canvas(state.db.pool(), row, None, false)
        .await
        .map_err(canvas_write_error)?;
    notify_canvas_updated(&saved);
    Ok(ok(
        json!({"summary": summary(&saved), "document": document(&saved)?}),
    ))
}

async fn assign_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let project = body["projectId"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| AppError::bad_request("请提供目标项目 ID"))?;
    let mut row = writable(&state, &id, &body).await?;
    let mut fields = read_fields(&row.payload_json)?;
    fields.remove("workspaceProjectId");
    if project.is_empty() {
        fields.remove("projectId");
    } else {
        fields.insert("projectId".into(), json!(project));
    }
    row.payload_json = Value::Object(fields).to_string();
    let saved = team::save_canvas(state.db.pool(), row, Some(project.into()), false)
        .await
        .map_err(canvas_write_error)?;
    notify_canvas_updated(&saved);
    Ok(ok(document(&saved)?))
}

async fn delete_canvas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> ApiResult<Value> {
    let state = team_admin_scope(&state, &headers).await?;
    team::delete_canvas(state.db.pool(), &state.workspace_id, &id, q.expected()?).await?;
    Ok(ok(json!({"deleted": true})))
}

async fn history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    let revision = team::canvas_revision(state.db.pool(), &state.workspace_id, &id).await?;
    let rows = team::history(state.db.pool(), &state.workspace_id, &id).await?;
    let snapshots: Vec<_> = rows.iter().map(snapshot_row_to_summary).collect();
    Ok(ok(
        json!({"snapshots": snapshots, "currentRevision": revision}),
    ))
}

async fn snapshot(
    state: &AppState,
    id: &str,
    sid: &str,
) -> Result<CanvasSnapshotRow, crate::ApiError> {
    repo::get_canvas_snapshot(state.db.pool(), &state.workspace_id, id, sid)
        .await?
        .ok_or_else(|| AppError::not_found("画布历史版本不存在").into())
}

async fn get_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, sid)): Path<(String, String)>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, false).await?;
    let mut row = current(&state, &id).await?;
    let snap = snapshot(&state, &id, &sid).await?;
    let metadata = snapshot_row_to_summary(&snap);
    row.title = snap.title;
    row.payload_json = snap.payload_json;
    row.revision = snap.revision;
    row.updated_at = snap.content_updated_at;
    Ok(ok(
        json!({"snapshot": metadata, "project": document(&row)?}),
    ))
}

async fn restore_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, sid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let state = team_scope(&state, &headers, true).await?;
    let mut row = writable(&state, &id, &body).await?;
    let snap = snapshot(&state, &id, &sid).await?;
    let mut fields = read_fields(&snap.payload_json)?;
    fields.remove("projectId");
    fields.remove("workspaceProjectId");
    if !row.project_id.is_empty() {
        fields.insert("projectId".into(), json!(row.project_id));
    }
    row.title = snap.title;
    row.payload_json = encode_fields(&state, fields).await?;
    let saved = team::save_canvas(state.db.pool(), row, None, true)
        .await
        .map_err(canvas_write_error)?;
    notify_canvas_updated(&saved);
    Ok(ok(json!({"project": summary(&saved)})))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/team/projects", get(list_projects).post(create_project))
        .route(
            "/team/projects/{id}",
            patch(rename_project).delete(delete_project),
        )
        .route("/team/canvases", get(list_canvases).post(create_canvas))
        .route(
            "/team/canvases/{id}",
            get(get_canvas)
                .put(save_canvas)
                .patch(crate::routes_canvas_compat::delta::team)
                .delete(delete_canvas),
        )
        .route("/team/canvases/{id}/project", put(assign_project))
        .route("/team/canvases/{id}/revision", get(get_revision))
        .route("/team/canvases/{id}/history", get(history))
        .route("/team/canvases/{id}/history/{sid}", get(get_snapshot))
        .route(
            "/team/canvases/{id}/history/{sid}/restore",
            post(restore_snapshot),
        )
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
}
