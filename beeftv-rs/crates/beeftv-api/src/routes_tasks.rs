//! 任务受理、原单查询、取回与文本增量回放。

use crate::{ApiError, ApiResult, AppState, ListQuery, ok, routes_plugins::CreateTaskBindingSpec};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
};
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::{
    models::{TaskRecovery, TaskRow},
    repo::{self, CreateTaskBindingInput, CreateTaskInput},
};
use beeftv_tasks::text_replay::TextEvent;
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{convert::Infallible, time::Duration};
use tokio_stream::{StreamExt as _, wrappers::BroadcastStream};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskView {
    #[serde(flatten)]
    task: TaskRow,
    retry_input_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_context: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt_group_id: Option<String>,
}

fn retry_hash(task: &TaskRow) -> String {
    sha256_hex(&format!("retry-input-v1\0{}\0{}", task.attempts, task.input_json))
}

fn view(mut task: TaskRow) -> TaskView {
    let retry_input_hash = retry_hash(&task);
    let mut input = serde_json::from_str::<Value>(&task.input_json).unwrap_or(Value::Null);
    beeftv_core::model_config::hide(&mut input);
    task.input_json = input.to_string();
    let metadata = &input["metadata"];
    if task.client_operation_id.is_none() {
        task.client_operation_id = metadata["clientOperationId"].as_str().map(str::to_owned);
    }
    let client_context = metadata.as_object().map(|obj| {
        let mut context = serde_json::Map::new();
        for key in [
            "source",
            "sceneId",
            "conversationId",
            "messageId",
            "nodeId",
            "batchIndex",
            "batchCount",
            "domainProjectId",
            "chapterId",
            "chapterOperation",
            "shotId",
            "workflowStepId",
            "artifactType",
        ] {
            if let Some(value) = obj.get(key).filter(|v| v.is_string() || v.is_number()) {
                context.insert(key.into(), value.clone());
            }
        }
        Value::Object(context)
    });
    TaskView {
        retry_input_hash,
        client_context,
        retry_of: metadata["retryOf"].as_str().map(str::to_owned),
        attempt_group_id: metadata["attemptGroupId"].as_str().map(str::to_owned),
        task,
    }
}

async fn list_tasks(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Vec<TaskView>> {
    let items = repo::list_tasks(
        state.db.pool(),
        &state.workspace_id,
        query.project_id.as_deref(),
        query.active_only.unwrap_or(false),
        query.page_size,
    )
    .await?;
    Ok(ok(items.into_iter().map(view).collect()))
}

async fn owned_task(state: &AppState, id: &str) -> Result<TaskRow, ApiError> {
    repo::get_task(state.db.pool(), &state.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在").into())
}

async fn get_task(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<TaskView> {
    Ok(ok(view(owned_task(&state, &id).await?)))
}

fn operation_id(raw: Option<&Value>) -> Result<Option<String>, AppError> {
    let Some(value) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let key = value
        .as_str()
        .ok_or_else(|| AppError::bad_request("clientOperationId 必须是字符串"))?
        .trim();
    if !(8..=128).contains(&key.len())
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
    {
        return Err(AppError::bad_request("clientOperationId 格式无效"));
    }
    Ok(Some(key.to_owned()))
}

async fn by_operation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> ApiResult<TaskView> {
    let project = query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| AppError::bad_request("查询任务需要画布标识"))?;
    let key =
        operation_id(Some(&Value::String(id)))?.ok_or_else(|| AppError::bad_request("缺少提交标识"))?;
    let task = repo::task_by_operation(state.db.pool(), &state.workspace_id, &key)
        .await?
        .filter(|task| task.project_id == project)
        .ok_or_else(|| AppError::not_found("尚未找到这次提交的任务"))?;
    Ok(ok(view(task)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTaskRequest {
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    client_operation_id: Option<Value>,
    #[serde(default)]
    logical_model_id: String,
    #[serde(rename = "type", default)]
    task_type: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    operation: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    input: Option<serde_json::Value>,
    #[serde(default)]
    input_json: Option<String>,
    #[serde(default)]
    canvas_project_id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    bindings: Vec<CreateTaskBindingSpec>,
}

#[derive(Debug, Deserialize)]
struct TextEventsQuery {
    #[serde(default)]
    after: Option<u64>,
}

fn validate_no_inline_secrets(value: &Value) -> Result<(), AppError> {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if beeftv_core::model_config::credential_key(key) {
                    return Err(AppError::bad_request(
                        "任务输入含不受支持的凭证字段，请使用模型渠道配置",
                    ));
                }
                validate_no_inline_secrets(value)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_no_inline_secrets(item)?;
            }
        }
        Value::String(s) if s.starts_with("https://") || s.starts_with("http://") => {
            if let Ok(url) = url::Url::parse(s)
                && (!url.username().is_empty()
                    || url.password().is_some()
                    || url.query_pairs().any(|(key, _)| {
                        beeftv_core::model_config::credential_key(&key)
                            || matches!(
                                key.to_ascii_lowercase().as_str(),
                                "signature" | "x-amz-signature" | "sig" | "key"
                            )
                    }))
            {
                return Err(AppError::bad_request(
                    "任务输入不能包含带访问凭证的链接，请使用已保存的资源",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn encrypt_task_input_secrets(data_dir: &std::path::Path, input: &mut Value) -> Result<(), AppError> {
    let mut protected = Vec::new();
    if let Some(config) = input.get_mut("config").and_then(Value::as_object_mut) {
        for name in ["apiKey", "secretKey", "headers"] {
            let Some(value) = config.remove(name).filter(|v| !v.is_null()) else {
                continue;
            };
            let clear = match value {
                Value::String(text) if name != "headers" => text.trim().to_owned(),
                Value::Array(ref array) if name == "headers" && array.is_empty() => continue,
                Value::Object(ref obj) if name == "headers" && obj.is_empty() => continue,
                Value::Array(_) | Value::Object(_) if name == "headers" => value.to_string(),
                _ => return Err(AppError::bad_request("渠道凭证或请求头格式无效")),
            };
            if !clear.is_empty() {
                protected.push((format!("{name}Encrypted"), clear));
            }
        }
    }
    validate_no_inline_secrets(input)?;
    for (field, clear) in protected {
        let encrypted = beeftv_core::crypto::encrypt(data_dir, &clear).map_err(AppError::internal)?;
        input["config"][field] = Value::String(encrypted);
    }
    Ok(())
}

fn validate_generation(
    task_type: &str,
    operation: &str,
    provider: &str,
    input: &Value,
) -> Result<(), AppError> {
    if [task_type, operation]
        .iter()
        .any(|v| v.starts_with("cloud_agent") || *v == "agent_memory_compact")
        || !input["cloudAgent"].is_null()
    {
        return Err(AppError::bad_request("旧版内置 Agent 任务类型已停用"));
    }
    if task_type.is_empty() || !input.is_object() {
        return Err(AppError::bad_request("任务类型和输入对象不能为空"));
    }
    if provider.eq_ignore_ascii_case("mock")
        && input
            .pointer("/config/baseUrl")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(AppError::bad_request("请选择已配置的真实模型渠道"));
    }
    Ok(())
}

async fn validate_retry(
    state: &AppState,
    req: &CreateTaskRequest,
    metadata: &Value,
) -> Result<Option<TaskRow>, ApiError> {
    let Some(parent_id) = metadata.get("retryOf").filter(|v| !v.is_null()) else {
        if !metadata["retryOutcome"].is_null() || !metadata["retryInputHash"].is_null() {
            return Err(AppError::bad_request("重试信息缺少原任务编号").into());
        }
        return Ok(None);
    };
    let id = parent_id
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AppError::bad_request("原任务编号无效"))?;
    let parent = owned_task(state, id).await?;
    let (decision, _) = parent.disposition();
    if parent.task_type != req.task_type
        || parent.project_id != req.project_id
        || decision.phase != "failed"
        || decision.regenerate == "blocked"
    {
        return Err(AppError::conflict("原任务不可重复提交，请先核对原结果").into());
    }
    let expected = &metadata["retryOutcome"];
    let input_hash = &metadata["retryInputHash"];
    if (decision.regenerate == "confirm" || !expected.is_null() || !input_hash.is_null())
        && (expected != &json!(decision) || input_hash != &Value::String(retry_hash(&parent)))
    {
        return Err(AppError::conflict("原任务状态或输入已变化，请重新确认").into());
    }
    Ok(Some(parent))
}

fn task_bindings(req: &mut CreateTaskRequest) -> Result<Vec<CreateTaskBindingInput>, AppError> {
    if !req.canvas_project_id.is_empty() || !req.node_id.is_empty() {
        req.bindings.push(CreateTaskBindingSpec {
            canvas_project_id: std::mem::take(&mut req.canvas_project_id),
            node_id: std::mem::take(&mut req.node_id),
            target_type: "canvas_node".into(),
            target_field: "result".into(),
        });
    }
    let mut bindings = Vec::new();
    for entry in std::mem::take(&mut req.bindings) {
        if entry.canvas_project_id.trim().is_empty() || entry.node_id.trim().is_empty() {
            return Err(AppError::bad_request("任务绑定缺少画布或节点编号"));
        }
        let binding = CreateTaskBindingInput {
            task_id: String::new(),
            canvas_project_id: entry.canvas_project_id,
            node_id: entry.node_id,
            target_type: if entry.target_type.is_empty() {
                "canvas_node".into()
            } else {
                entry.target_type
            },
            target_field: if entry.target_field.is_empty() {
                "result".into()
            } else {
                entry.target_field
            },
        };
        bindings.push(binding);
    }
    Ok(bindings)
}

async fn create_task(
    State(state): State<AppState>,
    Json(mut req): Json<CreateTaskRequest>,
) -> ApiResult<TaskView> {
    req.project_id = req.project_id.trim().to_owned();
    req.task_type = req.task_type.trim().to_owned();
    req.prompt = req.prompt.trim().to_owned();
    req.operation = req.operation.trim().to_owned();
    let mut input = match (req.input.take(), req.input_json.take()) {
        (Some(_), Some(_)) => return Err(AppError::bad_request("请只提交一种任务输入").into()),
        (Some(value), None) => value,
        (None, Some(raw)) => {
            serde_json::from_str(&raw).map_err(|_| AppError::bad_request("任务输入格式无效"))?
        }
        (None, None) => json!({}),
    };
    validate_generation(&req.task_type, &req.operation, &req.provider, &input)?;
    let top = operation_id(req.client_operation_id.as_ref())?;
    let nested = operation_id(input.pointer("/metadata/clientOperationId"))?;
    if top.is_some() && nested.is_some() && top != nested {
        return Err(AppError::bad_request("两个 clientOperationId 不一致").into());
    }
    let key = top.or(nested);
    if !input["metadata"].is_null() && !input["metadata"].is_object() {
        return Err(AppError::bad_request("任务 metadata 必须是对象").into());
    }
    if let Some(id) = &key {
        input["metadata"]["clientOperationId"] = json!(id);
    }
    let bindings = task_bindings(&mut req)?;
    let targets: Vec<Value> = bindings
        .iter()
        .map(|b| json!([b.canvas_project_id, b.node_id, b.target_type, b.target_field]))
        .collect();

    // 加密有随机性。按规范化后的请求计算摘要，避免同一次重发被误判为不同请求。
    let fingerprint = if key.is_some() {
        let mut normalized = json!([
            req.project_id,
            req.task_type,
            req.prompt,
            req.operation,
            req.provider,
            req.model,
            req.logical_model_id,
            input,
            targets
        ]);
        normalized.sort_all_objects();
        sha256_hex(&normalized.to_string())
    } else {
        String::new()
    };
    let retry_parent = validate_retry(&state, &req, &input["metadata"]).await?;
    if retry_parent.is_some() && key.is_none() {
        return Err(AppError::bad_request("重新生成需要唯一的提交标识").into());
    }
    encrypt_task_input_secrets(state.db.data_dir(), &mut input)?;
    let task = repo::admit_task(
        state.db.pool(),
        &state.workspace_id,
        CreateTaskInput {
            project_id: req.project_id,
            client_operation_id: key,
            task_type: req.task_type,
            prompt: req.prompt,
            operation: req.operation,
            provider: req.provider,
            model: req.model,
            input_json: input.to_string(),
        },
        &fingerprint,
        bindings,
        retry_parent.as_ref(),
    )
    .await?;
    state.worker.notify();
    Ok(ok(view(task)))
}

async fn cancel_task(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<TaskView> {
    let task = repo::cancel_task(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;
    if task.status == "cancelled" {
        state.worker.cancel(&id).await;
    }
    Ok(ok(view(task)))
}

async fn resume(state: &AppState, row: &TaskRow, recover: bool) -> Result<TaskRow, ApiError> {
    let input = serde_json::from_str(&row.input_json)
        .map_err(|_| AppError::conflict("原任务输入无法读取，未重新提交"))?;
    validate_generation(&row.task_type, &row.operation, &row.provider, &input)?;
    let task = repo::requeue_task(state.db.pool(), &state.workspace_id, row, recover).await?;
    state.worker.notify();
    Ok(task)
}

async fn retry_task(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<TaskView> {
    let row = owned_task(&state, &id).await?;
    Ok(ok(view(resume(&state, &row, false).await?)))
}

async fn recover_task(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<TaskView> {
    let row = owned_task(&state, &id).await?;
    Ok(ok(view(resume(&state, &row, true).await?)))
}

async fn query_provider(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let row = owned_task(&state, &id).await?;
    if row.disposition().1 != Some(TaskRecovery::PollProvider) {
        return Err(AppError::conflict("没有可查询的上游任务，请核对原任务").into());
    }
    let mut task = resume(&state, &row, true).await?;
    // 复用 Worker 的原单轮询。请求超时或断开不再开第二条查询，也不把入队当成已取回。
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        task = owned_task(&state, &id).await?;
        if !matches!(task.status.as_str(), "queued" | "running") {
            break;
        }
    }
    let recovered = task
        .outcome
        .as_ref()
        .is_some_and(|outcome| outcome.phase == "ready");
    let provider_status = match (task.status.as_str(), task.error_code.as_str()) {
        ("succeeded", _) | (_, "DELIVERY_PENDING" | "BINDING_PENDING") => "succeeded",
        ("failed", "UPSTREAM_FAILED") => "failed",
        ("queued" | "running", _) => "pending",
        _ => "unknown",
    };
    Ok(ok(
        json!({"task":view(task), "providerStatus":provider_status, "recovered":recovered}),
    ))
}

/// 文本任务 SSE 游标事件流：`GET /api/tasks/{id}/text-events`
/// 优先命中内存 `TextReplayHub`，进程重启或内存淘汰后自动从 `task_text_delta` 回放。
async fn task_text_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TextEventsQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let task = repo::get_task(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;

    let header_cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let after = query.after.or(header_cursor).unwrap_or(0);

    let (backlog, rx) = match state.text_replay.peek_backlog(&id, after).await {
        Some((ev, rx)) => (ev, rx),
        None => {
            let db_deltas = repo::list_task_text_deltas_after(
                state.db.pool(),
                &state.workspace_id,
                &id,
                after as i64,
            )
            .await?;
            let mut events: Vec<TextEvent> = db_deltas
                .into_iter()
                .map(|d| TextEvent {
                    id: d.sequence as u64,
                    event: "delta".to_string(),
                    data: d.content,
                })
                .collect();
            let active = matches!(task.status.as_str(), "queued" | "running" | "text_replay");
            let rx = if active {
                state.text_replay.subscribe(&id, after).await.1
            } else {
                let done_id = events.last().map(|e| e.id + 1).unwrap_or(after + 1);
                events.push(TextEvent {
                    id: done_id,
                    event: "done".to_string(),
                    data: serde_json::json!({ "status": task.status }).to_string(),
                });
                None
            };
            (events, rx)
        }
    };

    let max_backlog_id = backlog.iter().map(|e| e.id).max().unwrap_or(after);
    let initial = futures::stream::iter(backlog.into_iter().map(|ev| {
        Ok(Event::default()
            .id(ev.id.to_string())
            .event(ev.event)
            .data(ev.data))
    }));

    let live = match rx {
        Some(receiver) => {
            futures::future::Either::Left(BroadcastStream::new(receiver).filter_map(move |msg| {
                match msg {
                    Ok(ev) if ev.id > max_backlog_id => Some(Ok(Event::default()
                        .id(ev.id.to_string())
                        .event(ev.event)
                        .data(ev.data))),
                    _ => None,
                }
            }))
        }
        None => futures::future::Either::Right(futures::stream::empty()),
    };

    Ok(Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    ))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/by-operation/{id}", get(by_operation))
        .route("/tasks/{id}", get(get_task))
        .route("/tasks/{id}/cancel", post(cancel_task))
        .route("/tasks/{id}/retry", post(retry_task))
        .route("/tasks/{id}/recover", post(recover_task))
        .route("/tasks/{id}/query-provider", post(query_provider))
        .route("/tasks/{id}/text-events", get(task_text_events))
}
