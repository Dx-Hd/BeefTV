use super::*;
use beeftv_db::repo_team_ledger::jobs::status::{self, Status};
use std::collections::HashSet;

fn project(mut item: Status) -> Value {
    let settled = item.charge["status"] == "settled";
    let reserved = item.charge["status"] == "reserved";
    let verdict = &mut item.outcome;
    // 生成成功、已结算和已写入目标节点是三份独立证据。未交付前不开放再生成。
    if verdict.phase == "ready" && (!item.delivered || !settled) {
        verdict.regenerate = "blocked".into();
        if settled {
            verdict.phase = "retrievable".into();
            verdict.reason = "delivery_pending".into();
        } else {
            verdict.phase = "fetching".into();
            verdict.reason = "settlement_pending".into();
        }
    } else if verdict.phase == "failed" && reserved && verdict.regenerate != "blocked" {
        verdict.regenerate = "blocked".into();
        verdict.reason = "settlement_pending".into();
    }
    let delay = match verdict.phase.as_str() {
        "running" | "fetching" => 2500,
        "ready" => 0,
        "failed"
            if !reserved
                && !matches!(
                    verdict.reason.as_str(),
                    "cancellation_pending" | "settlement_pending"
                ) =>
        {
            0
        }
        _ => 30000,
    };
    json!({"charge":item.charge,"taskStatus":item.task_status,"progress":item.progress,
        "error":item.error,"errorCode":item.error_code,"outcome":verdict,
        "active":delay!=0,"pollAfterMs":delay})
}

pub(super) async fn read(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let member = actor(&s, &h, false).await?;
    strict(&body, &["canvasId", "taskIds"])?;
    let canvas = key(&body, "canvasId")?;
    let requested = body["taskIds"]
        .as_array()
        .filter(|ids| (1..=status::MAX_TASKS).contains(&ids.len()))
        .ok_or_else(invalid)?;
    let mut seen = HashSet::new();
    let ids = requested
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 160
                && id.trim() == *id
                && !id.chars().any(char::is_control)
                && seen.insert(*id)
        })
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Err(invalid().into());
    }
    let (revision, statuses) = status::batch(s.db.pool(), &member, canvas, &ids)
        .await
        .map_err(db_error)?;
    // 无权限、缺失或不可解码的记录均不回传，避免用批量接口探测其他成员的任务。
    let items = statuses.into_iter().map(project).collect::<Vec<_>>();
    Ok(ok(
        json!({"canvasId":canvas,"canvasRevision":revision,"items":items}),
    ))
}
