//! 协议插件注册表、统一沙箱/声明式引擎调试与任务结果绑定路由。

use crate::{ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{Path, State},
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::TaskBindingRow,
    repo::{self, CreateTaskBindingInput},
};
use beeftv_providers::plugin_runtime::{JsProtocolSandbox, ProtocolPluginManifest};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateTaskBindingSpec {
    #[serde(default)]
    pub canvas_project_id: String,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub target_type: String,
    #[serde(default)]
    pub target_field: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestProtocolPluginRequest {
    #[serde(default)]
    plugin_id: String,
    #[serde(default)]
    script: String,
    #[serde(default = "default_fn_name")]
    function: String,
    #[serde(default)]
    input: Value,
}

fn default_fn_name() -> String {
    "buildSubmitRequest".to_string()
}

async fn list_protocol_plugins(
    State(state): State<AppState>,
    account: Option<axum::Extension<crate::access::Account>>,
) -> ApiResult<Vec<ProtocolPluginManifest>> {
    let registry = crate::routes_plugin_center::protocol_registry(&state, account, false).await?;
    Ok(ok(registry.list_manifests()))
}

async fn test_protocol_plugin(
    State(state): State<AppState>,
    account: Option<axum::Extension<crate::access::Account>>,
    Json(req): Json<TestProtocolPluginRequest>,
) -> ApiResult<Value> {
    let registry = crate::routes_plugin_center::protocol_registry(&state, account, true).await?;
    if !req.plugin_id.trim().is_empty()
        && let Some(reason) = registry.blocked_reason(&req.plugin_id)
    {
        return Err(AppError::forbidden(reason).into());
    }
    if !matches!(
        req.function.as_str(),
        "buildSubmitRequest" | "parseSubmitResponse" | "buildPollRequest" | "parsePollResponse"
    ) {
        return Err(AppError::bad_request("不支持的协议插件测试函数名").into());
    }

    let output = if !req.script.trim().is_empty() {
        JsProtocolSandbox::call_function(&req.script, &req.function, &req.input, 1500)
            .map_err(|e| AppError::bad_request(e.to_string()))?
    } else {
        let plugin = registry
            .get(req.plugin_id.trim())
            .ok_or_else(|| AppError::not_found("指定的协议插件不存在"))?;
        plugin
            .invoke_function(&req.function, &req.input)
            .map_err(|e| AppError::bad_request(e.to_string()))?
    };

    Ok(ok(output))
}

async fn list_task_bindings(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ApiResult<Vec<TaskBindingRow>> {
    let _task = repo::get_task(state.db.pool(), &state.workspace_id, &task_id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;
    let items =
        repo::list_task_bindings_by_task(state.db.pool(), &state.workspace_id, &task_id).await?;
    Ok(ok(items))
}

async fn create_task_binding(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(req): Json<CreateTaskBindingSpec>,
) -> ApiResult<TaskBindingRow> {
    let _task = repo::get_task(state.db.pool(), &state.workspace_id, &task_id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;
    let row = repo::create_task_binding(
        state.db.pool(),
        &state.workspace_id,
        CreateTaskBindingInput {
            task_id,
            canvas_project_id: req.canvas_project_id,
            node_id: req.node_id,
            target_type: req.target_type,
            target_field: req.target_field,
        },
    )
    .await?;
    Ok(ok(row))
}

async fn list_canvas_bindings(
    State(state): State<AppState>,
    Path(canvas_id): Path<String>,
) -> ApiResult<Vec<TaskBindingRow>> {
    let _canvas = repo::get_canvas_project(state.db.pool(), &state.workspace_id, &canvas_id)
        .await?
        .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
    let items =
        repo::list_task_bindings_by_canvas(state.db.pool(), &state.workspace_id, &canvas_id)
            .await?;
    Ok(ok(items))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/plugins/protocols", get(list_protocol_plugins))
        .route("/plugins/protocols/test", post(test_protocol_plugin))
        .route(
            "/tasks/{id}/bindings",
            get(list_task_bindings).post(create_task_binding),
        )
        .route("/canvas/projects/{id}/bindings", get(list_canvas_bindings))
}
