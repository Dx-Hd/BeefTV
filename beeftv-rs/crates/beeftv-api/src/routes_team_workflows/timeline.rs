use super::*;
use beeftv_core::timeline::compile;

pub(super) async fn plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    member(&state, &headers, false).await?;
    Ok(ok(compile(&body).map_err(AppError::bad_request)?))
}
