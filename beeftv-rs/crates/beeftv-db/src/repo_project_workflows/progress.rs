use super::*;

fn transition(current: &str, next: &str) -> bool {
    if current == next {
        return true;
    }
    matches!(
        (current, next),
        ("pending", "ready" | "skipped")
            | ("ready", "running" | "skipped")
            | ("running", "review" | "completed" | "failed")
            | ("review", "running" | "completed" | "failed")
            | ("failed", "ready" | "running")
            | ("completed", "running")
            | ("skipped", "ready")
    )
}

async fn completion(db: &mut SqliteConnection, project: &str, s: &Step) -> Result<()> {
    if s.unit_id.is_empty() {
        return Ok(());
    }
    let unit = &s.unit_id;
    require_unit(db, project, unit).await?;
    match s.step_key.as_str() {
        "story" => {
            let source: String = sqlx::query_scalar(
                "SELECT COALESCE(source_text,'') FROM project_units WHERE project_id=? AND id=?",
            )
            .bind(project)
            .bind(unit)
            .fetch_one(db)
            .await?;
            if source.trim().is_empty() {
                return Err(invalid("章节正文为空，不能完成剧情阶段"));
            }
        }
        "assets" => {
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM project_asset_candidates
                WHERE project_id=? AND unit_id=? AND status='pending_confirmation')",
            )
            .bind(project)
            .bind(unit)
            .fetch_one(db)
            .await?;
            if pending {
                return Err(invalid("仍有待确认资产，不能完成资产拆分阶段"));
            }
        }
        "storyboard" | "previz" | "video" | "delivery" => {
            let kind = if s.step_key == "previz" {
                "action_board"
            } else {
                "video"
            };
            let (shots,versions,approved):(i64,i64,i64)=sqlx::query_as(
                "SELECT count(*),count(NULLIF(s.current_revision_id,'')),count(CASE WHEN EXISTS(
                SELECT 1 FROM shot_artifacts a WHERE a.project_id=s.project_id AND a.unit_id=s.unit_id AND a.shot_id=s.id
                  AND a.type=? AND a.selected=1 AND a.status='ready' AND a.revision_id=s.current_revision_id)
                THEN 1 END) FROM shots s WHERE s.project_id=? AND s.unit_id=?"
            ).bind(kind).bind(project).bind(unit).fetch_one(db).await?;
            if shots == 0 {
                return Err(invalid("当前章节还没有分镜，不能完成本阶段"));
            }
            if shots != versions {
                return Err(invalid("存在没有分镜版本的镜头，不能完成分镜阶段"));
            }
            if s.step_key != "storyboard" && shots != approved {
                return Err(invalid(if kind == "video" {
                    "仍有镜头缺少可交付视频，不能完成本阶段"
                } else {
                    "仍有镜头缺少已通过的动作预演，不能完成本阶段"
                }));
            }
        }
        _ => {}
    }
    Ok(())
}

/// 步骤、下一个待办及工作流修订号在调用方持有的写事务内同时更新。
pub(super) async fn persist(
    db: &mut SqliteConnection,
    project: &str,
    s: &Step,
    status: &str,
    output: &str,
    error: &str,
) -> Result<()> {
    let stamp = now();
    let done = matches!(status, "completed" | "skipped");
    let result = sqlx::query(
        "UPDATE workflow_step_instances SET status=?1,output_json=?2,error=?3,
        started_at=CASE WHEN ?1='running' THEN COALESCE(started_at,?4) ELSE started_at END,
        completed_at=CASE WHEN ?5 THEN ?4 ELSE NULL END,updated_at=?4
        WHERE id=?6 AND workflow_instance_id=?7 AND status=?8",
    )
    .bind(status)
    .bind(output)
    .bind(error)
    .bind(&stamp)
    .bind(done)
    .bind(&s.id)
    .bind(&s.workflow_instance_id)
    .bind(&s.status)
    .execute(&mut *db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("工作流步骤已变化，请刷新".into()));
    }
    let mut flow = if status == "failed" { "failed" } else { "active" };
    if done {
        let next: Option<String> = sqlx::query_scalar(
            "SELECT id FROM workflow_step_instances
            WHERE workflow_instance_id=? AND position>? ORDER BY position,id LIMIT 1",
        )
        .bind(&s.workflow_instance_id)
        .bind(s.position)
        .fetch_optional(&mut *db)
        .await?;
        if let Some(next) = next {
            sqlx::query("UPDATE workflow_step_instances SET status='ready',updated_at=? WHERE id=? AND status='pending'")
                .bind(&stamp).bind(next).execute(&mut *db).await?;
        } else {
            flow = "completed";
        }
    }
    let updated=sqlx::query("UPDATE workflow_instances SET status=?,revision=revision+1,updated_at=? WHERE project_id=? AND id=?")
        .bind(flow).bind(stamp).bind(project).bind(&s.workflow_instance_id).execute(db).await?;
    if updated.rows_affected() != 1 {
        return Err(missing("工作流不存在"));
    }
    Ok(())
}

pub async fn update_step(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    key: &str,
    body: &Value,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    active(&mut tx, user, project).await?;
    let current = step(&mut tx, project, key).await?;
    let status = text(body, "status");
    if !transition(&current.status, status) {
        return Err(invalid("当前工作流步骤不能直接切换到目标状态"));
    }
    if status == "completed" {
        completion(&mut tx, project, &current).await?
    }
    let output = text(body, "outputJson");
    let output = if output.is_empty() { "{}" } else { output };
    if serde_json::from_str::<Value>(output).is_err() {
        return Err(invalid("制作步骤输出必须是有效 JSON"));
    }
    let error = text(body, "error");
    if current.status != status || current.output_json != output || current.error != error {
        persist(&mut tx, project, &current, status, output, error).await?;
        touch(&mut tx, user, project).await?;
    }
    let stored = step(&mut tx, project, key).await?;
    tx.commit().await?;
    Ok(json!(stored))
}
