use super::*;
use crate::workflow_executor::{Subscription, spawn_workflow_run};
use std::{collections::HashMap, time::Duration};

const LONG_POLL_MS: u64 = 15_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Watch {
    id: String,
    version: Option<u64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    items: Vec<Watch>,
    wait_ms: Option<u64>,
}

pub(super) async fn changes(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let invalid = || AppError::bad_request("工作流状态查询参数无效");
    let request: Request = serde_json::from_value(body).map_err(|_| invalid())?;
    let wait = request.wait_ms.unwrap_or(LONG_POLL_MS);
    if wait > LONG_POLL_MS || !(1..=100).contains(&request.items.len()) {
        return Err(invalid().into());
    }
    let mut wanted = HashMap::new();
    for item in request.items {
        if item.id.trim().is_empty()
            || item.id.len() > 160
            || item.id.trim() != item.id
            || item.id.chars().any(char::is_control)
            || wanted
                .insert(item.id, item.version.unwrap_or(u64::MAX))
                .is_some()
        {
            return Err(invalid().into());
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait);
    // 先订阅再读，覆盖用户操作、执行器和重启恢复。不信任通知中的状态或权限。
    let mut listener = Subscription::new(&state);
    loop {
        let rows =
            repo::workflow_runs::watch_rows(state.db.pool(), &state.workspace_id, &wanted).await?;
        let runs: Vec<Value> = rows
            .iter()
            .map(run_row_to_dto)
            .filter(|v| {
                v["id"].as_str().and_then(|id| wanted.get(id)).copied() != v["version"].as_u64()
            })
            .collect();
        if !runs.is_empty() || tokio::time::Instant::now() >= deadline {
            return Ok(ok(json!({"runs":runs})));
        }
        if tokio::time::timeout_at(deadline, listener.wait(&wanted))
            .await
            .is_ok()
        {
            // 同一批就绪步骤的事务通常接连完成，合并相邻的状态变化。
            tokio::time::sleep_until(
                deadline.min(tokio::time::Instant::now() + Duration::from_millis(100)),
            )
            .await;
        }
    }
}

pub(super) async fn pause(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    set_paused(s, id, true).await
}

pub(super) async fn resume(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    set_paused(s, id, false).await
}

async fn set_paused(state: AppState, id: String, paused: bool) -> ApiResult<Value> {
    for _ in 0..8 {
        let mut row = repo::get_workflow_run(state.db.pool(), &state.workspace_id, &id)
            .await?
            .ok_or_else(|| AppError::not_found("工作流运行记录不存在"))?;
        if !matches!(row.status.as_str(), "queued" | "running" | "paused") {
            return Err(AppError::conflict("工作流已结束，请核对当前运行状态").into());
        }
        if (row.status == "paused") == paused {
            return Ok(ok(run_row_to_dto(&row)));
        }
        if repo::workflow_runs::set_paused(state.db.pool(), &mut row, paused).await? {
            if !paused {
                state.worker.notify();
            }
            spawn_workflow_run(state, row.clone());
            return Ok(ok(run_row_to_dto(&row)));
        }
    }
    Err(AppError::conflict("工作流状态已变更，请刷新后重试").into())
}
