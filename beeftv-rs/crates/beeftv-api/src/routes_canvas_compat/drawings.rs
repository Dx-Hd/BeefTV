use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, State},
    routing::get,
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{DbError, repo_canvas::drawings};
use serde_json::{Value, json};

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/canvas-projects/{id}/drawings", get(list))
        .route(
            "/canvas-projects/{id}/drawings/{drawing}",
            get(detail).put(put).delete(delete),
        )
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
}

async fn list(State(state): State<AppState>, Path(canvas): Path<String>) -> ApiResult<Value> {
    let notes = drawings::list(state.db.pool(), &state.workspace_id, &canvas).await?;
    Ok(ok(json!({"drawings":notes})))
}

async fn detail(
    State(state): State<AppState>,
    Path((canvas, id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let drawing = drawings::get(state.db.pool(), &state.workspace_id, &canvas, id.trim()).await?;
    Ok(ok(json!({"drawing":drawing})))
}

async fn put(
    State(state): State<AppState>,
    Path((canvas, id)): Path<(String, String)>,
    Json(mut body): Json<Value>,
) -> ApiResult<Value> {
    let drawing = body
        .get_mut("drawing")
        .filter(|value| value.is_object())
        .ok_or_else(|| AppError::bad_request("画板数据格式错误"))?
        .take();
    let d: drawings::DrawingInput =
        serde_json::from_value(drawing).map_err(|_| AppError::bad_request("画板数据格式错误"))?;
    if d.revision.is_none() {
        return Err(AppError::new(428, "缺少画板版本，请保留草稿后重新加载").into());
    }
    let drawing = drawings::put(state.db.pool(), &state.workspace_id, &canvas, id.trim(), d)
        .await
        .map_err(|err| match err {
            DbError::RevisionConflict { .. } => crate::ApiError(
                AppError::conflict("画板已有更新，请保留草稿并加载最新版本")
                    .with_reason(ErrorReason::Custom("stale_revision".into())),
            ),
            other => other.into(),
        })?
        .ok_or_else(|| {
            AppError::conflict("画板已删除，不能重新导入")
                .with_reason(ErrorReason::Custom("failed_precondition".into()))
        })?;
    Ok(ok(json!({"drawing":drawing})))
}

async fn delete(
    State(state): State<AppState>,
    Path((canvas, id)): Path<(String, String)>,
) -> ApiResult<Value> {
    drawings::delete(state.db.pool(), &state.workspace_id, &canvas, id.trim()).await?;
    Ok(ok(json!({"id":id})))
}
