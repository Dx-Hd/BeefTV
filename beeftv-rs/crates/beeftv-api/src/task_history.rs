//! 以 SQLite 序号为唯一事件游标。实时请求、重连和服务重启后的回放读取同一份已提交数据。
use super::{TaskView, owned_task, view};
use crate::{ApiError, ApiResult, AppState, ok};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{TaskRow, TaskTextDeltaRow},
    repo,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, convert::Infallible, time::Duration};

#[derive(Deserialize)]
struct Cursor {
    after: Option<String>,
}
#[derive(Deserialize)]
struct Append {
    content: String,
}
#[derive(Deserialize)]
struct Complete {
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Replay {
    status: String,
    stage: String,
    progress: i64,
    complete: bool,
    deltas: Vec<TaskTextDeltaRow>,
    #[serde(skip_serializing_if = "String::is_empty")]
    text_draft: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    final_text: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
}

fn cursor(query: Cursor, headers: HeaderMap) -> Result<i64, AppError> {
    let invalid = || AppError::bad_request("after 和 Last-Event-ID 必须是非负整数");
    let last = headers
        .get("last-event-id")
        .map(|v| v.to_str().map_err(|_| invalid()))
        .transpose()?;
    let mut after = 0;
    for raw in [query.after.as_deref(), last]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
    {
        after = after.max(raw.parse::<i64>().ok().filter(|n| *n >= 0).ok_or_else(invalid)?);
    }
    Ok(after)
}

async fn text_task(state: &AppState, id: &str) -> Result<TaskRow, ApiError> {
    let task = owned_task(state, id).await?;
    if !matches!(task.task_type.as_str(), "text" | "canvas_text" | "text_replay") {
        return Err(AppError::bad_request("只有文本任务支持增量回放").into());
    }
    Ok(task)
}

async fn read(state: &AppState, id: &str, after: i64) -> Result<Replay, ApiError> {
    let task = text_task(state, id).await?;
    let mut deltas =
        repo::list_task_text_deltas_after(state.db.pool(), &state.workspace_id, id, after).await?;
    if !TaskRow::manual_replay(&task.input_json) {
        // 原生 Worker 的持久增量使用 {"text": "..."}；手动回放输入是原始正文。
        for delta in &mut deltas {
            if let Ok(v) = serde_json::from_str::<Value>(&delta.content)
                && let Some(text) = v.get("text").and_then(Value::as_str)
            {
                delta.content = text.to_owned();
                delta.byte_count = text.len() as i64;
            }
        }
    }
    let complete = matches!(task.status.as_str(), "failed" | "cancelled" | "succeeded");
    let final_text = if task.status == "succeeded" {
        serde_json::from_str::<Value>(&task.result_json)
            .ok()
            .and_then(|v| v["text"].as_str().map(str::to_owned))
    } else {
        None
    };
    Ok(Replay {
        status: task.status,
        stage: task.stage,
        progress: task.progress,
        complete,
        deltas,
        text_draft: task.text_draft,
        final_text,
        error: task.error,
    })
}

async fn list(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Cursor>,
    headers: HeaderMap,
) -> ApiResult<Replay> {
    Ok(ok(read(&state, &id, cursor(q, headers)?).await?))
}

async fn append(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<Append>,
) -> ApiResult<TaskTextDeltaRow> {
    text_task(&state, &id).await?;
    if input.content.trim().is_empty() || input.content.len() > repo::MAX_DELTA_BYTES {
        return Err(AppError::bad_request("文本增量不能为空或超过 64 KB").into());
    }
    Ok(ok(repo::append_replay_delta(
        state.db.pool(),
        &state.workspace_id,
        &id,
        input.content,
    )
    .await?))
}

async fn complete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<Complete>,
) -> ApiResult<TaskView> {
    text_task(&state, &id).await?;
    if input.text.trim().is_empty() || input.text.len() > repo::MAX_TEXT_BYTES {
        return Err(AppError::bad_request("文本不能为空或超过 2 MB").into());
    }
    repo::complete_text_replay(state.db.pool(), &state.workspace_id, &id, &input.text).await?;
    Ok(ok(view(owned_task(&state, &id).await?)))
}

struct StreamState {
    app: AppState,
    id: String,
    cursor: i64,
    progress: Value,
    done: bool,
    pending: VecDeque<Event>,
}

impl StreamState {
    fn push(&mut self, mut replay: Replay) {
        let progress = json!({"status":replay.status,"stage":replay.stage,"progress":replay.progress});
        if self.progress != progress {
            self.pending
                .push_back(Event::default().event("progress").data(progress.to_string()));
            self.progress = progress;
        }
        for delta in replay.deltas.drain(..) {
            self.cursor = delta.sequence;
            let payload = json!({"sequence":delta.sequence,"content":delta.content});
            self.pending.push_back(
                Event::default()
                    .id(delta.sequence.to_string())
                    .event("delta")
                    .data(payload.to_string()),
            );
        }
        if replay.complete {
            self.done = true;
            self.pending
                .push_back(Event::default().event("terminal").data(json!(replay).to_string()));
        }
    }
}

async fn events(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Cursor>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let cursor = cursor(q, headers)?;
    let initial = read(&app, &id, cursor).await?;
    let mut feed = StreamState {
        app,
        id,
        cursor,
        progress: Value::Null,
        done: false,
        pending: VecDeque::new(),
    };
    feed.push(initial);
    let stream = futures::stream::unfold(feed, |mut feed| async move {
        loop {
            if let Some(event) = feed.pending.pop_front() {
                return Some((Ok::<_, Infallible>(event), feed));
            }
            if feed.done {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
            match read(&feed.app, &feed.id, feed.cursor).await {
                Ok(next) => feed.push(next),
                Err(_) => {
                    feed.done = true;
                    feed.pending.push_back(
                        Event::default()
                            .event("error")
                            .data(json!({"message":"文本流暂时不可用"}).to_string()),
                    );
                }
            }
        }
    });
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("no-cache, no-transform"),
    );
    Ok(response)
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/tasks/{id}/text-events", get(events))
        .route("/tasks/{id}/text-deltas", get(list).post(append))
        .route("/tasks/{id}/text-replay-complete", post(complete))
}
