//! Output cards are projections of completed operations and their owned results.
//! Free-form turn output, tool text, and caller input cannot create cards.
use super::{DbError, Operation, SqliteConnection, SqlitePool, Value, json};
use std::collections::HashSet;

pub(super) async fn bind_export(
    db: &mut SqliteConnection,
    op: &Operation,
    result: &Value,
) -> Result<(), DbError> {
    let id = result["resourceId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| DbError::Invalid("工程包缺少文件回执".into()))?;
    let bound = sqlx::query(
        "UPDATE resources SET upload_key=?1 WHERE user_id=?2 AND id=?3 AND status='ready'
         AND mime_type='application/zip' AND size>0 AND coalesce(upload_key,'')=''
         AND NOT EXISTS (SELECT 1 FROM resources WHERE user_id=?2 AND upload_key=?1)",
    )
    .bind(format!("project-export:{}", op.id))
    .bind(&op.user)
    .bind(id)
    .execute(db)
    .await?;
    if bound.rows_affected() != 1 {
        return Err(DbError::Conflict(
            "工程包与原操作不匹配，请核对导出结果".into(),
        ));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Receipt {
    op: String,
    op_id: String,
    canvas_id: String,
    result_json: String,
}

pub async fn turn_outputs(
    pool: &SqlitePool,
    user: &str,
    session: &str,
    turn: &str,
    legacy: bool,
) -> Result<Vec<Value>, DbError> {
    if user.is_empty() || session.is_empty() || turn.is_empty() {
        return Ok(vec![]);
    }
    let mut tx = pool.begin().await?;
    let sql = if legacy {
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='assistant_turns')")
            .fetch_one(&mut *tx).await?;
        if !exists {
            return Ok(vec![]);
        }
        "SELECT r.op,r.op_id,t.canvas_id,r.result_json FROM agent_op_records r
         JOIN assistant_turns t ON t.user_id=r.user_id AND t.turn_id=r.turn_id
         JOIN agent_sessions s ON s.user_id=t.user_id AND s.canvas_project_id=t.canvas_id
         JOIN canvas_projects c ON c.user_id=t.user_id AND c.id=t.canvas_id
         WHERE r.user_id=? AND s.id=? AND r.turn_id=? AND r.status='succeeded'
         AND (t.durable_session_id=s.id OR (COALESCE(t.durable_session_id,'')='' AND EXISTS (
            SELECT 1 FROM agent_messages m WHERE m.session_id=s.id AND m.id=t.turn_id)))
         AND r.op IN ('canvas.timeline.render','canvas.project.export') AND r.result_json IS NOT NULL
         ORDER BY r.created_at,r.op_id"
    } else {
        "SELECT r.op,r.op_id,t.canvas_id,r.result_json FROM operation_receipts r
         JOIN rs_assistant_turns t ON t.user_id=r.user_id AND t.id=r.turn_id
         JOIN agent_sessions s ON s.user_id=t.user_id AND s.canvas_project_id=t.canvas_id AND s.id=t.session_id
         JOIN canvas_projects c ON c.user_id=t.user_id AND c.id=t.canvas_id
         WHERE r.user_id=? AND t.session_id=? AND r.turn_id=? AND r.actor='assistant'
         AND r.op IN ('canvas.timeline.render','canvas.project.export') AND r.result_json IS NOT NULL
         ORDER BY r.created_at,r.op_id"
    };
    let rows = sqlx::query_as::<_, Receipt>(sql)
        .bind(user)
        .bind(session)
        .bind(turn)
        .fetch_all(&mut *tx)
        .await?;
    let mut seen = HashSet::new();
    let mut outputs = vec![];
    for row in rows {
        let Ok(result) = serde_json::from_str::<Value>(&row.result_json) else {
            continue;
        };
        if row.op_id.is_empty() || result["canvasId"] != row.canvas_id {
            continue;
        }
        let mut card =
            if row.op == "canvas.timeline.render" {
                let Some(id) = result["taskId"].as_str().filter(|v| !v.is_empty()) else {
                    continue;
                };
                let valid: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=? AND project_id=? AND id=?
                 AND type='timeline_render' AND provider='local' AND client_operation_id=?)",
                )
                .bind(user)
                .bind(&row.canvas_id)
                .bind(id)
                .bind(format!("assistant-render:{}", row.op_id))
                .fetch_one(&mut *tx)
                .await?;
                if !valid || !seen.insert(("video", id.to_owned())) {
                    continue;
                }
                json!({"kind":"video","taskId":id})
            } else {
                let Some(id) = result["resourceId"].as_str().filter(|v| !v.is_empty()) else {
                    continue;
                };
                let valid:bool=sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM resources WHERE user_id=? AND id=? AND status='ready'
                 AND mime_type='application/zip' AND upload_key=?)"
            ).bind(user).bind(id).bind(format!("project-export:{}",row.op_id))
                .fetch_one(&mut *tx).await?;
                if !valid || !seen.insert(("project", id.to_owned())) {
                    continue;
                }
                let name = result["fileName"]
                    .as_str()
                    .filter(|v| {
                        !v.contains(['/', '\\'])
                            && !v.chars().any(char::is_control)
                            && v.ends_with(".zip")
                    })
                    .unwrap_or("BeefTV-project.zip");
                json!({"kind":"project","resourceId":id,"fileName":name})
            };
        if let Some(revision) = result["sourceRevision"].as_i64().filter(|n| *n >= 0) {
            card["sourceRevision"] = json!(revision);
        }
        outputs.push(card);
    }
    tx.commit().await?;
    Ok(outputs)
}
