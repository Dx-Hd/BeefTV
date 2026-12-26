mod archive;
mod media;
mod projection;

use super::{
    ApiError, ApiResult, AppError, AppState, DefaultBodyLimit, HeaderMap, Json, Path,
    State, Value, get, json, ok, team_scope,
};
use crate::routes_team_workspace::resolve_active_team_and_member;
use axum::body::Bytes;
use beeftv_db::repo_team_projects::{archive as db, drawings};
use sha2::{Digest, Sha256};

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/team/canvases/{id}/drawings/{drawing}",
            get(read_drawing)
                .put(save_drawing)
                .delete(delete_drawing)
                .layer(DefaultBodyLimit::max(64 << 20)),
        )
        .route(
            "/team/canvas-copies/{operation}",
            get(copy_status)
                .post(copy_canvas)
                .layer(DefaultBodyLimit::max(1 << 20)),
        )
        .route(
            "/team/canvas-imports/{operation}",
            get(import_status)
                .post(import_canvas)
                .layer(DefaultBodyLimit::max(12 << 20)),
        )
}

async fn read_drawing(
    State(s): State<AppState>,
    h: HeaderMap,
    Path((canvas, id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let s = team_scope(&s, &h, false).await?;
    let drawing = drawings::drawing(s.db.pool(), &s.workspace_id, &canvas, &id).await?;
    Ok(ok(json!({"drawing":drawing})))
}

async fn save_drawing(
    State(s): State<AppState>,
    h: HeaderMap,
    Path((canvas, id)): Path<(String, String)>,
    Json(mut body): Json<Value>,
) -> ApiResult<Value> {
    let s = team_scope(&s, &h, true).await?;
    let item = body
        .get_mut("drawing")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| AppError::bad_request("画板数据格式错误"))?;
    if item.get("revision").is_none_or(Value::is_null) {
        return Err(AppError::new(428, "缺少画板版本，请保留本地草稿后重新加载").into());
    }
    item.entry("drawingId").or_insert_with(|| json!(id));
    item.entry("engine").or_insert_with(|| json!("excalidraw"));
    item.entry("pageCount").or_insert_with(|| json!(1));
    item.entry("snapshot").or_insert_with(|| json!({}));
    if !item.contains_key("shapeCount") {
        let count = item["snapshot"]["elements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["isDeleted"] != true)
            .count();
        item.insert("shapeCount".into(), json!(count));
    }
    let drawing =
        drawings::save_drawing(s.db.pool(), &s.workspace_id, &canvas, &id, &body["drawing"])
            .await?;
    Ok(ok(json!({"drawing":drawing})))
}

async fn delete_drawing(
    State(s): State<AppState>,
    h: HeaderMap,
    Path((canvas, id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let s = team_scope(&s, &h, true).await?;
    drawings::drawing(s.db.pool(), &s.workspace_id, &canvas, &id).await?;
    // 其他成员的草稿可能仍在引用此绘图。与 Go 一样，只允许移除节点。
    Err(AppError::conflict("团队绘图可能仍有成员在使用，暂不支持删除绘图文档").into())
}

async fn principal(
    state: &AppState,
    h: &HeaderMap,
    op: &str,
    write: bool,
) -> Result<(String, String), AppError> {
    let (team, member) = resolve_active_team_and_member(state, h).await?;
    if !(matches!(
        member.role.as_str(),
        "admin" | "owner" | "editor" | "member"
    ) || !write && member.role == "viewer")
    {
        return Err(AppError::forbidden("当前成员无权执行此操作"));
    }
    if op.is_empty()
        || op.len() > 128
        || !op
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"._:-".contains(&v))
    {
        return Err(AppError::bad_request("操作编号无效"));
    }
    Ok((team.id, member.id))
}

async fn copy_status(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(op): Path<String>,
) -> ApiResult<Value> {
    let (team, member) = principal(&s, &h, &op, false).await?;
    Ok(ok(
        drawings::copy_status(s.db.pool(), &team, &member, &op).await?
    ))
}

async fn copy_canvas(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(op): Path<String>,
    raw: Bytes,
) -> ApiResult<Value> {
    let (team, member) = principal(&s, &h, &op, true).await?;
    if !super::validate_json_keys(&raw) {
        return Err(AppError::bad_request("画布复制请求无效").into());
    }
    let body =
        serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("画布复制请求无效"))?;
    Ok(ok(drawings::copy_canvas(
        s.db.pool(),
        &team,
        &member,
        &op,
        &raw,
        body,
    )
    .await?))
}

async fn import_status(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(op): Path<String>,
) -> ApiResult<Value> {
    let (team, member) = principal(&s, &h, &op, false).await?;
    Ok(ok(db::status(s.db.pool(), &team, &member, &op, None)
        .await?
        .ok_or_else(|| AppError::not_found("没有此导入记录"))?))
}

fn invalid() -> AppError {
    AppError::bad_request("画布归档不完整、格式不受支持或引用无效")
}

async fn import_canvas(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(op): Path<String>,
    bytes: Bytes,
) -> ApiResult<Value> {
    let (team, member) = principal(&s, &h, &op, true).await?;
    if h.get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        != Some("application/zip")
    {
        return Err(AppError::bad_request("请上传 ZIP 画布备份").into());
    }
    let hash = hex::encode(Sha256::digest(&bytes));
    if let Some(saved) = db::status(s.db.pool(), &team, &member, &op, Some(&hash)).await? {
        return Ok(ok(saved));
    }
    let archive = tokio::task::spawn_blocking(move || archive::unpack(bytes))
        .await
        .map_err(AppError::internal)??;
    // 客户端取消时继续完成事务或清理本次尝试创建的对象，回执由操作号查询。
    tokio::spawn(async move {
        let mut plan = db::Plan::default();
        let result: Result<_, ApiError> = async {
            let files = media::stage(&s, &team, &archive.media, &mut plan.media).await?;
            projection::bind(archive, &mut plan)?;
            media::publish(&s, &team, &files, &mut plan.media).await?;
            let (current, active) = principal(&s, &h, &op, true).await?;
            if (current.as_str(), active.as_str()) != (team.as_str(), member.as_str()) {
                return Err(AppError::forbidden("团队或成员已变更").into());
            }
            Ok(db::commit(s.db.pool(), &team, &member, &op, &hash, &mut plan).await?)
        }
        .await;
        if !matches!(&result, Ok((_, true))) {
            media::cleanup(&s, &plan.media).await;
        }
        Ok(ok(result?.0))
    })
    .await
    .map_err(AppError::internal)?
}
