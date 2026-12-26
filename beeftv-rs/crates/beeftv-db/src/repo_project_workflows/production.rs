//! 制作上下文只接收当前画布已有的可用产物，不创建或重新提交生成任务。
use super::*;

#[derive(Debug, thiserror::Error)]
pub enum ProductionError {
    #[error(transparent)]
    Storage(#[from] DbError),
    #[error("{1}")]
    Conflict(&'static str, &'static str),
}

impl From<sqlx::Error> for ProductionError {
    fn from(e: sqlx::Error) -> Self {
        Self::Storage(e.into())
    }
}
type Response<T> = std::result::Result<T, ProductionError>;
use ProductionError::Conflict;

async fn proposal(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    canvas: &str,
    req: &Value,
) -> Response<Value> {
    active(db, user, project).await?;
    let unit = text(req, "unitId");
    let shot = text(req, "shotId");
    let key = text(req, "stepKey");
    let kind = outputs::artifact(key).ok_or_else(|| invalid("请选择分镜、预演、视频或交付阶段"))?;
    if unit.is_empty() {
        return Err(invalid("请选择制作章节").into());
    }
    require_unit(db, project, unit).await?;
    let owner: String = sqlx::query_scalar(
        "SELECT COALESCE(project_id,'') FROM canvas_projects WHERE id=? AND user_id=?",
    )
    .bind(canvas)
    .bind(user)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| missing("画布不存在"))?;
    if !owner.is_empty() && owner != project {
        return Err(Conflict(
            "production_canvas_project_conflict",
            "画布已经属于其他项目，请先明确调整归属",
        ));
    }
    let (unit_id, revision): (String, String) = sqlx::query_as(
        "SELECT unit_id,COALESCE(current_revision_id,'') FROM shots WHERE project_id=? AND id=?",
    )
    .bind(project)
    .bind(shot)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| missing("镜头不存在"))?;
    if unit_id != unit || revision.is_empty() {
        return Err(invalid("镜头不属于所选章节或没有可用版本").into());
    }
    let linked=owner==project && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM canvas_unit_links WHERE project_id=? AND unit_id=? AND canvas_id=?)")
        .bind(project).bind(unit).bind(canvas).fetch_one(&mut *db).await?;
    let step:String=sqlx::query_scalar("SELECT s.id FROM workflow_instances w JOIN workflow_step_instances s ON s.workflow_instance_id=w.id
        WHERE w.project_id=? AND w.unit_id=? AND w.scope='unit' AND s.step_key=? ORDER BY w.created_at DESC LIMIT 1")
        .bind(project).bind(unit).bind(key).fetch_optional(db).await?.unwrap_or_default();
    Ok(
        json!({"projectId":project,"canvasId":canvas,"unitId":unit,"shotId":shot,"shotRevisionId":revision,
        "stepKey":key,"workflowStepId":step,"artifactType":kind,"linked":linked,"workflowAvailable":!step.is_empty()}),
    )
}

pub async fn context(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    canvas: &str,
    req: &Value,
) -> Response<Value> {
    let mut tx = pool.begin().await?;
    let view = proposal(&mut tx, user, project, canvas, req).await?;
    tx.commit().await?;
    Ok(view)
}

pub async fn register_canvas(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    canvas: &str,
    req: &Value,
) -> Response<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let old = proposal(&mut tx, user, project, canvas, req).await?;
    let revision = text(req, "shotRevisionId");
    if revision.is_empty() || old["shotRevisionId"] != revision {
        return Err(Conflict(
            "production_revision_conflict",
            "镜头已变化，请查看当前版本后重新确认关联",
        ));
    }
    let t = outputs::task(&mut tx, user, text(req, "taskId")).await?;
    if t.project_id != canvas {
        return Err(Conflict(
            "production_task_canvas_mismatch",
            "只能关联当前画布的生成任务",
        ));
    }
    if t.status != "succeeded" {
        return Err(Conflict(
            "production_output_not_ready",
            "原任务尚未完成，请等待原任务结果",
        ));
    }
    let requested = text(req, "resourceId");
    let available = outputs::resources(&t);
    if requested.is_empty() && available.len() > 1 {
        return Err(Conflict(
            "production_output_selection_required",
            "任务有多个产物，请明确选择要关联的素材",
        ));
    }
    let (resource, kind) = available
        .iter()
        .find(|(id, _)| requested.is_empty() || requested == id)
        .ok_or(Conflict(
            "production_output_not_ready",
            "原任务尚无匹配的可用素材，请先核对原任务结果",
        ))?;
    let (actual, status) = outputs::ready(&mut tx, user, resource).await?;
    if status != "ready" {
        return Err(Conflict(
            "production_output_not_ready",
            "素材仍在下载或保存，请等待原素材恢复",
        ));
    }
    if actual != *kind || outputs::media(text(&old, "stepKey")) != Some(kind.as_str()) {
        return Err(Conflict(
            "production_output_type_mismatch",
            "所选素材类型与制作阶段不一致",
        ));
    }
    let (shot, unit, artifact) = (
        text(&old, "shotId"),
        text(&old, "unitId"),
        text(&old, "artifactType"),
    );
    let unrelated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM production_task_links
        WHERE task_id=? AND (project_id<>? OR shot_id<>? OR artifact_type<>?))",
    )
    .bind(&t.id)
    .bind(project)
    .bind(shot)
    .bind(artifact)
    .fetch_one(&mut *tx)
    .await?;
    let existing = sqlx::query_as::<_, (String, String)>(
        "SELECT COALESCE(resource_id,''),COALESCE(revision_id,'') FROM shot_artifacts
        WHERE task_id=?",
    )
    .bind(&t.id)
    .fetch_all(&mut *tx)
    .await?;
    if unrelated || existing.iter().any(|(old, _)| old != resource) {
        return Err(Conflict(
            "production_task_already_linked",
            "此任务已关联其他产物，请使用已有制作记录",
        ));
    }
    if existing.iter().any(|(_, old)| old != revision) {
        return Err(Conflict(
            "production_output_revision_mismatch",
            "此任务已登记在旧镜头版本中，请查看已有制作记录",
        ));
    }
    if old["linked"] != true {
        crate::repo_project_context::link_in(&mut tx, user, project, canvas, unit, "storyboard").await?;
    }
    if old["workflowAvailable"] != true {
        ensure(&mut tx, user, project, unit).await?;
    }
    let context = proposal(&mut tx, user, project, canvas, req).await?;
    let fields = json!({"canvasId":canvas,"unitId":unit,"shotId":shot,"shotRevisionId":revision,"artifactType":artifact,
        "resourceId":resource,"mediaType":kind,"role":"output","metadataJson":"{\"source\":\"canvas_explicit_assignment\"}"});
    let step = outputs::register_in(
        &mut tx,
        user,
        project,
        text(&context, "workflowStepId"),
        &t,
        &fields,
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"context":context,"step":step,"taskId":t.id,"resourceId":resource}))
}
