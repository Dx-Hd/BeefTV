use crate::{
    ApiError, ApiResult, AppState, ok, routes_assets::asset_row_to_view,
    routes_canvas_compat::canvas_row_to_frontend_project,
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Request, State},
    http::Method,
    middleware::Next,
    response::Response,
    routing::get,
};
use beeftv_core::AppError;
use beeftv_db::repo_user_data as data;
use serde::Deserialize;
use serde_json::{Value, json};

async fn usage(State(s): State<AppState>) -> ApiResult<Value> {
    let (used, total, mb) =
        data::usage(s.db.pool(), &s.workspace_id, s.security.require_auth).await?;
    Ok(ok(
        json!({"usage":{"usedBytes":used,"totalBytes":total},"canvasDocumentMB":mb}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limit {
    #[serde(rename = "canvasDocumentMB")]
    mb: i64,
}

async fn save(
    State(s): State<AppState>,
    body: std::result::Result<Json<Limit>, axum::extract::rejection::JsonRejection>,
) -> ApiResult<Value> {
    let Json(input) = body.map_err(|_| AppError::bad_request("请填写 0 至 512 之间的整数"))?;
    let mb = data::set_limit(s.db.pool(), &s.workspace_id, input.mb).await?;
    Ok(ok(json!({"canvasDocumentMB":mb})))
}

async fn snapshot(State(s): State<AppState>) -> ApiResult<Value> {
    let (assets, canvases) = data::snapshot(s.db.pool(), &s.workspace_id).await?;
    let mut value = json!({});
    value["assets"] = Value::Array(assets.into_iter().map(|r| asset_row_to_view(&r)).collect());
    value["projects"] = Value::Array(
        canvases
            .into_iter()
            .map(|r| canvas_row_to_frontend_project(&r))
            .collect(),
    );
    Ok(ok(value))
}

// 放行对应请求的 JSON 封套开销。最终文档字节数在同一写事务内复核。
pub(crate) async fn canvas_body(
    State(s): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if matches!(*req.method(), Method::POST | Method::PUT)
        && matches!(
            req.uri().path().split('/').collect::<Vec<_>>().as_slice(),
            ["", "canvas-projects"]
                | ["", "canvas-projects", _]
                | ["", "canvas", "projects"]
                | ["", "canvas", "projects", _]
        )
    {
        let max = data::request_limit(s.db.pool()).await?;
        DefaultBodyLimit::max(max).apply(&mut req);
    }
    Ok(next.run(req).await)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/resources/storage-usage", get(usage).patch(save))
        .route("/user-data/snapshot", get(snapshot))
        .layer(DefaultBodyLimit::max(4096))
}
