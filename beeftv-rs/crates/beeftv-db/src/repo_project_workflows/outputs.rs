//! 任务归属、可用产物、镜头修订与项目素材的关联在同一事务内验证。
use super::*;
use sqlx::Connection;

pub(super) fn artifact(key: &str) -> Option<&'static str> {
    match key {
        "storyboard" => Some("storyboard"),
        "previz" => Some("action_board"),
        "video" => Some("video"),
        "delivery" => Some("delivery"),
        _ => None,
    }
}
pub(super) fn media(step: &str) -> Option<&'static str> {
    match step {
        "storyboard" | "previz" => Some("image"),
        "video" | "delivery" => Some("video"),
        _ => None,
    }
}

fn explicit(input: &Value, key: &str) -> bool {
    !text(input, key).is_empty()
}
fn assignment(input: &Value) -> Value {
    let mut fields = json!({});
    for k in [
        "workflowStepId",
        "domainProjectId",
        "unitId",
        "canvasId",
        "shotId",
        "shotRevisionId",
        "artifactType",
        "assetVersionId",
        "resourceId",
        "mediaType",
        "role",
        "metadataJson",
    ] {
        let value = if explicit(input, k) {
            &input[k]
        } else {
            &input["metadata"][k]
        };
        if let Some(s) = value.as_str().filter(|v| !v.trim().is_empty()) {
            fields[k] = json!(s.trim());
        }
    }
    if !explicit(&fields, "metadataJson")
        && let Some(metadata) = input["metadata"].get("artifactMetadata")
    {
        fields["metadataJson"] = json!(metadata.to_string());
    }
    fields
}

pub(super) async fn task(db: &mut SqliteConnection, user: &str, task_id: &str) -> Result<TaskRow> {
    sqlx::query_as(&format!("{TASK_SELECT} WHERE id=? AND user_id=?"))
        .bind(task_id)
        .bind(user)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| missing("原任务不存在"))
}

const PROJECT_TASK_FILTER:&str="t.user_id=?1 AND
       (t.project_id=?2 OR EXISTS(SELECT 1 FROM canvas_projects c WHERE c.user_id=t.user_id AND c.id=t.project_id
           AND c.project_id=?2 AND (EXISTS(SELECT 1 FROM production_task_links l
             WHERE l.project_id=?2 AND l.task_id=t.id AND l.canvas_id=c.id)
             OR CASE WHEN json_valid(t.input_json) THEN EXISTS(
                SELECT 1 FROM workflow_step_instances s JOIN workflow_instances w ON w.id=s.workflow_instance_id
                WHERE w.project_id=?2 AND s.id=COALESCE(json_extract(t.input_json,'$.workflowStepId'),
                  json_extract(t.input_json,'$.metadata.workflowStepId'))) ELSE 0 END)))";

pub(crate) async fn task_count(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
) -> std::result::Result<i64, DbError> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT count(*) FROM tasks t WHERE {PROJECT_TASK_FILTER}"
    ))
    .bind(user)
    .bind(project)
    .fetch_one(db)
    .await?)
}

pub(super) async fn tasks(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: Option<&str>,
) -> Result<Vec<TaskRow>> {
    // 先按项目和章节过滤，再取近期及活动任务，避免其他章节的任务挤掉当前镜头的最近一次失败。
    let sql=format!("{TASK_SELECT} t WHERE {PROJECT_TASK_FILTER}
       AND (?3 IS NULL OR EXISTS(SELECT 1 FROM production_task_links l WHERE l.task_id=t.id AND l.project_id=?2 AND l.unit_id=?3)
       OR EXISTS(SELECT 1 FROM workflow_step_tasks wt JOIN workflow_step_instances s ON s.id=wt.workflow_step_id
           JOIN workflow_instances w ON s.workflow_instance_id=w.id WHERE wt.task_id=t.id AND w.project_id=?2 AND w.unit_id=?3)
       OR CASE WHEN json_valid(t.input_json) THEN
         (COALESCE(json_extract(t.input_json,'$.unitId'),json_extract(t.input_json,'$.metadata.unitId'),
                 json_extract(t.input_json,'$.metadata.chapterId'))=?3
         OR EXISTS(SELECT 1 FROM shots s WHERE s.project_id=?2 AND s.unit_id=?3 AND
            s.id=COALESCE(json_extract(t.input_json,'$.shotId'),json_extract(t.input_json,'$.metadata.shotId')))
         OR EXISTS(SELECT 1 FROM workflow_step_instances s JOIN workflow_instances w ON s.workflow_instance_id=w.id
            WHERE w.project_id=?2 AND w.unit_id=?3 AND s.id=COALESCE(json_extract(t.input_json,'$.workflowStepId'),
              json_extract(t.input_json,'$.metadata.workflowStepId')))) ELSE 0 END)
       ORDER BY (t.status IN ('queued','running','text_replay')) DESC,t.updated_at DESC,t.id DESC LIMIT 200");
    let rows = sqlx::query_as::<_, TaskRow>(&sql)
        .bind(user)
        .bind(project)
        .bind(unit)
        .fetch_all(&mut *db)
        .await?;
    Ok(rows.into_iter().map(TaskRow::with_outcome).collect())
}

/// 进程可能在任务成功写入后、登记产物前退出。只补齐已绑定制作步骤的原单，不重新投递任务。
pub(super) async fn reconcile(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    rows: &[TaskRow],
) -> Result<()> {
    let candidates: Vec<_> = rows
        .iter()
        .filter(|t| t.status == "succeeded" && t.input_json.contains("workflowStepId"))
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = candidates.iter().map(|t| t.id.as_str()).collect();
    let registered: std::collections::HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT task_id FROM production_task_links WHERE task_id IN (SELECT value FROM json_each(?))",
    )
    .bind(json!(ids).to_string())
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    for row in candidates
        .into_iter()
        .rev()
        .filter(|t| !registered.contains(&t.id))
    {
        let input = serde_json::from_str::<Value>(&row.input_json).unwrap_or(Value::Null);
        let fields = assignment(&input);
        let key = text(&fields, "workflowStepId");
        if key.is_empty() {
            continue;
        }
        // 单条历史数据的目标若已删除、过期或被改动，不得影响其他原单，尤其不能留下半条资产。
        let mut savepoint = db.begin().await?;
        match register_in(&mut savepoint, user, project, key, row, &fields).await {
            Ok(_) => savepoint.commit().await?,
            Err(
                DbError::Invalid(_)
                | DbError::Conflict(_)
                | DbError::NotFound(_)
                | DbError::Forbidden(_),
            ) => savepoint.rollback().await?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn project_id(
    db: &mut SqliteConnection,
    user: &str,
    task_project: &str,
    input: &Value,
) -> Result<String> {
    let domain = text(input, "domainProjectId");
    if task_project.is_empty() {
        return Err(invalid("工作流任务必须属于项目或关联画布"));
    }
    let project: Option<String> =
        sqlx::query_scalar("SELECT id FROM projects WHERE user_id=? AND id=?")
            .bind(user)
            .bind(task_project)
            .fetch_optional(&mut *db)
            .await?;
    let resolved = if let Some(project) = project {
        project
    } else {
        sqlx::query_scalar("SELECT project_id FROM canvas_projects WHERE user_id=? AND id=? AND COALESCE(project_id,'')<>''")
            .bind(user).bind(task_project).fetch_optional(&mut *db).await?.ok_or_else(||missing("任务没有所属项目"))?
    };
    if !domain.is_empty() && domain != resolved {
        return Err(invalid("任务不属于指定项目"));
    }
    Ok(resolved)
}

struct Association {
    canvas: String,
    unit: String,
    shot: String,
    revision: String,
    artifact: String,
    selected: bool,
}

async fn scope(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    task_project: &str,
    step: &Step,
    input: &Value,
) -> Result<Association> {
    let mut canvas = text(input, "canvasId");
    if task_project != project {
        if !canvas.is_empty() && canvas != task_project {
            return Err(invalid("任务画布与产物画布不一致"));
        }
        if task_project.is_empty() {
            return Err(invalid("任务不属于当前项目"));
        }
        canvas = task_project;
    }
    if !canvas.is_empty()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE id=? AND user_id=? AND project_id=?)",
        )
        .bind(canvas)
        .bind(user)
        .bind(project)
        .fetch_one(&mut *db)
        .await?
    {
        return Err(invalid("画布不属于当前项目"));
    }
    let mut unit = text(input, "unitId").to_owned();
    if unit.is_empty() {
        unit = step.unit_id.clone()
    }
    if !step.unit_id.is_empty() && unit != step.unit_id {
        return Err(invalid("制作步骤不属于指定章节"));
    }
    let shot = text(input, "shotId");
    let mut revision = text(input, "shotRevisionId").to_owned();
    let mut selected = false;
    if !shot.is_empty() {
        let (shot_unit, current): (String, String) = sqlx::query_as(
            "SELECT unit_id,COALESCE(current_revision_id,'') FROM shots WHERE project_id=? AND id=?",
        )
        .bind(project)
        .bind(shot)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| missing("指定镜头不存在"))?;
        if unit.is_empty() {
            unit = shot_unit
        } else if unit != shot_unit {
            return Err(invalid("镜头不属于指定章节"));
        }
        if revision.is_empty() {
            revision = current.clone()
        }
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM shot_revisions WHERE shot_id=? AND id=?)",
        )
        .bind(shot)
        .bind(&revision)
        .fetch_one(&mut *db)
        .await?
        {
            return Err(invalid("镜头版本与指定镜头不一致"));
        }
        selected = revision == current;
    } else if !revision.is_empty() {
        return Err(invalid("镜头版本缺少所属镜头"));
    }
    if !unit.is_empty() {
        require_unit(db, project, &unit).await?;
    }
    let kind = text(input, "artifactType");
    let expected = artifact(&step.step_key).unwrap_or_default();
    if !kind.is_empty() && kind != expected {
        return Err(invalid("产物类型与制作阶段不一致"));
    }
    if !shot.is_empty() && expected.is_empty() {
        return Err(invalid("当前阶段不接受镜头产物"));
    }
    let version = text(input, "assetVersionId");
    if !version.is_empty() && !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM asset_versions v JOIN assets a ON a.id=v.asset_id
        JOIN project_asset_links l ON l.asset_id=v.asset_id WHERE l.project_id=? AND a.user_id=? AND v.id=?)")
        .bind(project).bind(user).bind(version).fetch_one(&mut *db).await?{
        return Err(missing("项目素材版本不存在"))
    }
    Ok(Association {
        canvas: canvas.to_owned(),
        unit,
        shot: shot.to_owned(),
        revision,
        selected,
        artifact: if !shot.is_empty() { expected } else { kind }.to_owned(),
    })
}

pub async fn validate_task(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    input: &Value,
) -> Result<()> {
    let raw = input
        .get("workflowStepId")
        .or_else(|| input["metadata"].get("workflowStepId"));
    if raw.is_none() {
        return Ok(());
    }
    if [
        input.get("workflowStepId"),
        input["metadata"].get("workflowStepId"),
    ]
    .into_iter()
    .flatten()
    .any(|v| !v.is_string() && !v.is_null())
    {
        return Err(invalid("工作流步骤标识无效"));
    }
    let request = assignment(input);
    let key = text(&request, "workflowStepId");
    if key.is_empty() {
        return Ok(());
    }
    let domain = project_id(db, user, project, &request).await?;
    active(db, user, &domain).await?;
    let current = step(db, &domain, key).await?;
    if current.status == "failed" {
        return Err(invalid("请先恢复失败的制作步骤"));
    }
    let target = scope(db, user, &domain, project, &current, &request).await?;
    if !target.shot.is_empty() {
        if !target.selected || !explicit(&request, "shotRevisionId") {
            return Err(DbError::Conflict("镜头版本已变化，请刷新后重新提交".into()));
        }
        if let Some(kind) = media(&current.step_key)
            && explicit(input, "mode")
            && text(input, "mode") != kind
        {
            return Err(invalid("任务媒体类型与制作阶段不一致"));
        }
    }
    Ok(())
}

fn local_id(raw: &str) -> Option<&str> {
    if let Some(s) = raw.strip_prefix("resource:") {
        return Some(s.trim()).filter(|s| !s.is_empty());
    }
    let path = raw.split(['?', '#']).next()?;
    let (_, suffix) = path.rsplit_once("/api/resources/")?;
    let value = suffix.strip_suffix("/file")?;
    (!value.is_empty() && !value.contains('/')).then_some(value)
}

fn extract(value: &Value, default: &str, out: &mut Vec<(String, String)>) {
    if let Some(list) = value.as_array() {
        for item in list {
            extract(item, default, out)
        }
        return;
    }
    if let Some(raw) = value.as_str() {
        if let Some(id) = local_id(raw) {
            out.push((id.to_owned(), default.to_owned()))
        }
        return;
    }
    if !value.is_object() {
        return;
    }
    let kind = ["kind", "mediaType", "mode"]
        .iter()
        .map(|k| text(value, k))
        .find(|s| matches!(*s, "video" | "image" | "audio"))
        .unwrap_or(default);
    let direct = text(value, "resourceId");
    let resource = ["storageKey", "url", "dataUrl", "resultUrl", "outputUrl"]
        .iter()
        .find_map(|k| local_id(text(value, k)))
        .or_else(|| local_id(direct))
        .or_else(|| (!direct.is_empty()).then_some(direct));
    if let Some(id) = resource {
        out.push((id.to_owned(), kind.to_owned()));
        return;
    }
    for (field, subkind) in [
        ("outputs", kind),
        ("images", "image"),
        ("image", "image"),
        ("video", "video"),
        ("audio", "audio"),
        ("clip", kind),
        ("result", kind),
        ("data", kind),
    ] {
        if let Some(child) = value.get(field) {
            extract(child, subkind, out);
        }
    }
}

pub(super) fn resources(task: &TaskRow) -> Vec<(String, String)> {
    let raw: Value = serde_json::from_str(&task.result_json).unwrap_or(Value::Null);
    let kind = if task.task_type.contains("video") {
        "video"
    } else if task.task_type.contains("audio") {
        "audio"
    } else {
        "image"
    };
    let mut outputs = vec![];
    extract(&raw, kind, &mut outputs);
    let mut seen = std::collections::HashSet::new();
    outputs.retain(|(key, _)| seen.insert(key.clone()));
    outputs
}

pub(super) async fn ready(
    db: &mut SqliteConnection,
    user: &str,
    resource: &str,
) -> Result<(String, String)> {
    sqlx::query_as("SELECT kind,status FROM resources WHERE user_id=? AND id=?")
        .bind(user)
        .bind(resource)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| missing("原任务素材不存在"))
}

async fn link_step(db: &mut SqliteConnection, step_id: &str, task_id: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO workflow_step_tasks(id,workflow_step_id,task_id,created_at) VALUES(?,?,?,?)
        ON CONFLICT(workflow_step_id,task_id) DO NOTHING",
    )
    .bind(id())
    .bind(step_id)
    .bind(task_id)
    .bind(now())
    .execute(db)
    .await?;
    Ok(())
}

async fn insert_artifact(
    db: &mut SqliteConnection,
    project: &str,
    a: &Association,
    task_id: &str,
    resource: &str,
    metadata: &str,
) -> Result<()> {
    let stamp = now();
    if a.selected {
        sqlx::query("UPDATE shot_artifacts SET selected=0,updated_at=? WHERE project_id=? AND shot_id=? AND type=? AND selected=1")
            .bind(&stamp).bind(project).bind(&a.shot).bind(&a.artifact).execute(&mut *db).await?;
    }
    sqlx::query("INSERT INTO shot_artifacts(id,project_id,unit_id,shot_id,revision_id,task_id,type,version,resource_id,status,selected,metadata_json,created_at,updated_at)
        SELECT ?,?,?,?,?,?,?,COALESCE(MAX(version),0)+1,?,?,?,?,?,? FROM shot_artifacts WHERE shot_id=? AND type=?")
        .bind(id()).bind(project).bind(&a.unit).bind(&a.shot).bind(&a.revision).bind(task_id).bind(&a.artifact)
        .bind(resource).bind(if a.selected{"ready"}else{"stale"}).bind(a.selected).bind(metadata).bind(&stamp).bind(&stamp)
        .bind(&a.shot).bind(&a.artifact).execute(db).await?;
    Ok(())
}

pub(super) async fn register_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    key: &str,
    t: &TaskRow,
    req: &Value,
) -> Result<Value> {
    active(db, user, project).await?;
    if t.status != "succeeded" {
        return Err(invalid("只有成功任务才能登记产物"));
    }
    let current = step(db, project, key).await?;
    let a = scope(db, user, project, &t.project_id, &current, req).await?;
    let original = assignment(&serde_json::from_str::<Value>(&t.input_json).unwrap_or(Value::Null));
    for (field, expected) in [
        ("domainProjectId", project),
        ("workflowStepId", key),
        ("unitId", &a.unit),
        ("canvasId", &a.canvas),
        ("shotId", &a.shot),
        ("shotRevisionId", &a.revision),
        ("artifactType", &a.artifact),
    ] {
        if explicit(&original, field) && text(&original, field) != expected {
            return Err(invalid("登记对象与任务原单不一致"));
        }
    }
    let outputs = resources(t);
    let requested = text(req, "resourceId");
    let (resource, kind) = if let Some((resource, kind)) = outputs
        .iter()
        .find(|(id, _)| requested.is_empty() || requested == id)
    {
        let (actual, status) = ready(db, user, resource).await?;
        if status != "ready"
            || actual != *kind
            || (explicit(req, "mediaType") && text(req, "mediaType") != kind)
            || media(&current.step_key).is_some_and(|expected| expected != kind)
        {
            return Err(invalid("任务素材尚未就绪或类型不符"));
        }
        (resource.as_str(), kind.as_str())
    } else if !requested.is_empty() || !a.shot.is_empty() || explicit(req, "assetVersionId") {
        return Err(invalid("指定素材并非原任务的可用产物"));
    } else {
        ("", "")
    };
    let existing:Option<(String,String,String,String,String,String)>=sqlx::query_as("SELECT p.project_id,COALESCE(p.workflow_step_id,''),COALESCE(p.shot_id,''),
        COALESCE(p.artifact_type,''),COALESCE(a.resource_id,''),COALESCE(a.revision_id,'') FROM production_task_links p
        LEFT JOIN shot_artifacts a ON p.task_id=a.task_id AND p.shot_id=a.shot_id AND p.artifact_type=a.type WHERE p.task_id=? LIMIT 1")
        .bind(&t.id).fetch_optional(&mut *db).await?;
    if let Some((old_project, step_id, shot, artifact, prior, revision)) = existing {
        if old_project != project
            || step_id != key
            || shot != a.shot
            || artifact != a.artifact
            || (!shot.is_empty() && (prior != resource || revision != a.revision))
        {
            return Err(DbError::Conflict(
                "该任务已有其他制作记录，不能更换产物".into(),
            ));
        }
        return Ok(json!(current));
    }
    if current.status == "failed" || (a.shot.is_empty() && current.status == "skipped") {
        return Err(invalid("当前制作步骤不能登记成功产物"));
    }
    let metadata = match text(req, "metadataJson") {
        "" => "{}",
        s => s,
    };
    if serde_json::from_str::<Value>(metadata).is_err() {
        return Err(invalid("产物元数据必须是有效 JSON"));
    }
    let role = match text(req, "role") {
        "" => "output",
        s => s,
    };
    if !matches!(
        role,
        "reference" | "start_frame" | "end_frame" | "keyframe" | "storyboard" | "output"
    ) {
        return Err(invalid("不支持的产物用途"));
    }
    let mut version = text(req, "assetVersionId").to_owned();
    if !a.shot.is_empty() && version.is_empty() {
        version = crate::repo_project_assets::ensure_generated_project_asset(
            db, user, project, &t.id, &a.shot, resource, kind, &t.prompt,
        )
        .await?;
    }
    let stamp = now();
    link_step(db, key, &t.id).await?;
    if !version.is_empty() {
        let written=sqlx::query("INSERT INTO asset_representations(id,task_id,asset_version_id,resource_id,media_type,role,metadata_json,created_at)
            VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING").bind(id()).bind(&t.id).bind(&version).bind(resource)
            .bind(kind).bind(role).bind(metadata).bind(&stamp).execute(&mut *db).await?;
        if written.rows_affected() != 1
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM asset_representations
            WHERE task_id=? AND asset_version_id=? AND resource_id=? AND media_type=? AND role=?)",
            )
            .bind(&t.id)
            .bind(&version)
            .bind(resource)
            .bind(kind)
            .bind(role)
            .fetch_one(&mut *db)
            .await?
        {
            return Err(DbError::Conflict("素材版本已有其他任务产物".into()));
        }
    }
    sqlx::query("INSERT INTO production_task_links(id,task_id,project_id,canvas_id,unit_id,shot_id,workflow_step_id,artifact_type,created_at,updated_at)
        VALUES(?,?,?,?,?,?,?,?,?,?)").bind(id()).bind(&t.id).bind(project).bind(&a.canvas).bind(&a.unit)
        .bind(&a.shot).bind(key).bind(&a.artifact).bind(&stamp).bind(&stamp).execute(&mut *db).await?;
    let output = if explicit(req, "outputJson") {
        text(req, "outputJson")
    } else if t.result_json.is_empty() {
        "{}"
    } else {
        &t.result_json
    };
    if serde_json::from_str::<Value>(output).is_err() {
        return Err(invalid("任务输出必须是有效 JSON"));
    }
    if !a.shot.is_empty() {
        insert_artifact(db, project, &a, &t.id, resource, metadata).await?;
        if a.selected && matches!(current.status.as_str(), "pending" | "ready" | "running") {
            progress::persist(db, project, &current, "running", output, "").await?;
        }
    } else if current.status != "completed" {
        progress::persist(db, project, &current, "completed", output, "").await?;
    }
    touch(db, user, project).await?;
    Ok(json!(step(db, project, key).await?))
}

pub async fn register_output(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    key: &str,
    body: &Value,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let original = task(&mut tx, user, text(body, "taskId")).await?;
    let result = register_in(&mut tx, user, project, key, &original, body).await?;
    tx.commit().await?;
    Ok(result)
}

/// 工作线程只登记已有终态，失败原单保持可查，不把整个章节变成不可重试的失败步骤。
pub async fn capture_task(pool: &SqlitePool, user: &str, task_id: &str) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let original = task(&mut tx, user, task_id).await?;
    let input = serde_json::from_str::<Value>(&original.input_json).unwrap_or(Value::Null);
    let fields = assignment(&input);
    let key = text(&fields, "workflowStepId");
    if !key.is_empty()
        && matches!(
            original.status.as_str(),
            "succeeded" | "failed" | "cancelled"
        )
    {
        let project = project_id(&mut tx, user, &original.project_id, &fields).await?;
        if original.status == "succeeded" {
            register_in(&mut tx, user, &project, key, &original, &fields).await?;
        } else {
            active(&mut tx, user, &project).await?;
            let current = step(&mut tx, &project, key).await?;
            scope(
                &mut tx,
                user,
                &project,
                &original.project_id,
                &current,
                &fields,
            )
            .await?;
            link_step(&mut tx, key, task_id).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
