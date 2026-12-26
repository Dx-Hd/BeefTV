use super::{REFERENCE, Reference, Revision, SHOT, Shot, require_unit};
use crate::{DbError, repo_project_context as context, repo_project_workflows};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

type Result<T> = std::result::Result<T, DbError>;

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct RevisionInput {
    plot_description: String,
    action: String,
    dialogue: String,
    shot_size: String,
    camera_angle: String,
    camera_movement: String,
    duration_ms: i64,
    image_prompt: String,
    video_prompt: String,
    negative_prompt: String,
    continuity_notes: String,
    action_beats: Option<Vec<Map<String, Value>>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateShot {
    id: String,
    unit_id: String,
    title: String,
    description: String,
    position: i64,
    duration_ms: i64,
    status: String,
    revision: RevisionInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Link {
    asset_version_id: String,
    role: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replace {
    shots: Vec<Entry>,
    expected_shot_ids: Option<Vec<String>>,
    expected_revision: i64,
    #[serde(default)]
    source_task_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    title: String,
    description: String,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default)]
    revision: RevisionInput,
    asset_version_ids: Option<Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("本章分镜已变化，请刷新后重新确认")]
    ShotsChanged,
    #[error("项目已被其他操作更新，请重新加载后再保存")]
    ProjectChanged,
}

fn missing() -> DbError {
    DbError::NotFound("未找到该项目镜头".into())
}
fn new_id() -> String {
    Uuid::new_v4().to_string()
}

async fn load(db: &mut SqliteConnection, project: &str, shot: &str) -> Result<Shot> {
    sqlx::query_as(&format!("{SHOT} WHERE s.project_id=? AND s.id=?"))
        .bind(project)
        .bind(shot)
        .fetch_optional(db)
        .await?
        .ok_or_else(missing)
}

fn trimmed(s: &str) -> String {
    s.trim().to_owned()
}

impl RevisionInput {
    fn revision(&self, user: &str, shot: &Shot, now: &str) -> Result<Revision> {
        let plot = if self.plot_description.trim().is_empty() {
            shot.description.trim()
        } else {
            self.plot_description.trim()
        };
        if plot.is_empty() {
            return Err(DbError::Invalid("镜头画面描述不能为空".into()));
        }
        let duration = if self.duration_ms == 0 {
            shot.duration_ms
        } else {
            self.duration_ms
        };
        if duration < 0 {
            return Err(DbError::Invalid("镜头时长不能为负数".into()));
        }
        let beats = serde_json::to_string(self.action_beats.as_deref().unwrap_or_default())
            .map_err(|_| DbError::Invalid("动作节拍格式无效".into()))?;
        Ok(Revision {
            id: new_id(),
            shot_id: shot.id.clone(),
            version: 1,
            plot_description: plot.into(),
            duration_ms: duration,
            action: trimmed(&self.action),
            dialogue: trimmed(&self.dialogue),
            shot_size: trimmed(&self.shot_size),
            camera_angle: trimmed(&self.camera_angle),
            camera_movement: trimmed(&self.camera_movement),
            image_prompt: trimmed(&self.image_prompt),
            video_prompt: trimmed(&self.video_prompt),
            negative_prompt: trimmed(&self.negative_prompt),
            continuity_notes: trimmed(&self.continuity_notes),
            action_beats_json: beats,
            created_by: user.into(),
            created_at: now.into(),
        })
    }
}

async fn stale(db: &mut SqliteConnection, project: &str, shot: &str, now: &str) -> Result<()> {
    sqlx::query(
        "UPDATE shot_artifacts SET status='stale',selected=0,updated_at=?
         WHERE project_id=? AND shot_id=? AND status NOT IN ('failed','stale')",
    )
    .bind(now)
    .bind(project)
    .bind(shot)
    .execute(db)
    .await?;
    Ok(())
}

async fn invalidate(db: &mut SqliteConnection, project: &str, unit: &str, now: &str) -> Result<()> {
    repo_project_workflows::invalidate_unit(db, project, unit, "storyboard", now).await
}

// 新增和修改共用一条版本写入路径。先核对原版本指针，再在同一事务中追加版本、使旧产物失效。
async fn store(
    db: &mut SqliteConnection,
    user: &str,
    mut s: Shot,
    input: &RevisionInput,
    create: bool,
) -> Result<(Shot, Revision)> {
    let mut r = input.revision(user, &s, &s.updated_at)?;
    s.description = r.plot_description.clone();
    s.duration_ms = r.duration_ms;
    if create {
        sqlx::query(
            "INSERT INTO shots (id,project_id,unit_id,current_revision_id,title,description,position,duration_ms,status,created_at,updated_at)
            VALUES(?,?,?,?,?,?,?,?,?,?,?)"
        ).bind(&s.id).bind(&s.project_id).bind(&s.unit_id).bind(&r.id).bind(&s.title).bind(&s.description)
            .bind(s.position).bind(s.duration_ms).bind(&s.status).bind(&s.created_at).bind(&s.updated_at).execute(&mut *db).await?;
    } else {
        let updated=sqlx::query(
            "UPDATE shots SET unit_id=?,current_revision_id=?,title=?,description=?,position=?,duration_ms=?,status=?,updated_at=?
            WHERE id=? AND project_id=? AND coalesce(current_revision_id,'')=?"
        ).bind(&s.unit_id).bind(&r.id).bind(&s.title).bind(&s.description).bind(s.position).bind(s.duration_ms)
            .bind(&s.status).bind(&s.updated_at).bind(&s.id).bind(&s.project_id).bind(&s.current_revision_id).execute(&mut *db).await?;
        if updated.rows_affected() != 1 {
            return Err(DbError::Conflict("镜头版本已变化，请刷新后再试".into()));
        }
        r.version = sqlx::query_scalar(
            "SELECT coalesce(max(version),0)+1 FROM shot_revisions WHERE shot_id=?",
        )
        .bind(&s.id)
        .fetch_one(&mut *db)
        .await?;
        stale(db, &s.project_id, &s.id, &s.updated_at).await?;
    }
    sqlx::query(
        "INSERT INTO shot_revisions(id,shot_id,version,plot_description,action,dialogue,shot_size,camera_angle,
        camera_movement,duration_ms,image_prompt,video_prompt,negative_prompt,continuity_notes,action_beats_json,created_by,created_at)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
    ).bind(&r.id).bind(&r.shot_id).bind(r.version).bind(&r.plot_description).bind(&r.action).bind(&r.dialogue)
        .bind(&r.shot_size).bind(&r.camera_angle).bind(&r.camera_movement).bind(r.duration_ms).bind(&r.image_prompt)
        .bind(&r.video_prompt).bind(&r.negative_prompt).bind(&r.continuity_notes).bind(&r.action_beats_json)
        .bind(&r.created_by).bind(&r.created_at).execute(db).await?;
    s.current_revision_id = r.id.clone();
    Ok((s, r))
}

impl Shot {
    fn fresh(project: &str, unit: &str, now: &str) -> Self {
        Self {
            id: new_id(),
            project_id: project.into(),
            unit_id: unit.into(),
            current_revision_id: String::new(),
            title: String::new(),
            description: String::new(),
            position: 0,
            duration_ms: 0,
            status: "draft".into(),
            created_at: now.into(),
            updated_at: now.into(),
        }
    }
}

pub async fn save(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    input: CreateShot,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let now = Utc::now().to_rfc3339();
    let create = input.id.trim().is_empty();
    let mut shot = if create {
        Shot::fresh(project, input.unit_id.trim(), &now)
    } else {
        load(&mut tx, project, input.id.trim()).await?
    };
    let before = shot.unit_id.clone();
    if !input.unit_id.trim().is_empty() {
        shot.unit_id = trimmed(&input.unit_id);
    }
    if !shot.unit_id.is_empty() {
        require_unit(&mut tx, project, &shot.unit_id).await?;
    }
    shot.title = trimmed(&input.title);
    if shot.title.is_empty() {
        return Err(DbError::Invalid("镜头标题不能为空".into()));
    }
    shot.description = trimmed(&input.description);
    if input.position < 0 || input.duration_ms < 0 {
        return Err(DbError::Invalid("镜头顺序和时长不能为负数".into()));
    }
    shot.position = input.position;
    shot.duration_ms = input.duration_ms;
    if !input.status.trim().is_empty() {
        shot.status = trimmed(&input.status);
    }
    if !matches!(
        shot.status.as_str(),
        "draft" | "ready" | "running" | "review" | "completed" | "failed"
    ) {
        return Err(DbError::Invalid("不支持的镜头状态".into()));
    }
    shot.updated_at = now.clone();
    let (shot, _) = store(&mut tx, user, shot, &input.revision, create).await?;
    if before != shot.unit_id {
        invalidate(&mut tx, project, &before, &now).await?;
    }
    invalidate(&mut tx, project, &shot.unit_id, &now).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(json!({"shot":shot}))
}

pub async fn revise(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    shot_id: &str,
    input: RevisionInput,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let mut shot = load(&mut tx, project, shot_id).await?;
    if !shot.unit_id.is_empty() {
        require_unit(&mut tx, project, &shot.unit_id).await?;
    }
    shot.updated_at = Utc::now().to_rfc3339();
    shot.status = "draft".into();
    let (shot, revision) = store(&mut tx, user, shot, &input, false).await?;
    invalidate(&mut tx, project, &shot.unit_id, &shot.updated_at).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(json!({"shot":shot,"revision":revision}))
}

async fn verify_version(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    version: &str,
) -> Result<()> {
    let valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM asset_versions v JOIN project_asset_links l ON l.asset_id=v.asset_id
         JOIN assets a ON a.id=v.asset_id WHERE l.project_id=? AND a.user_id=? AND v.id=?
         AND coalesce(a.status,'')<>'archived' AND coalesce(v.status,'')<>'archived')"
    ).bind(project).bind(user).bind(version).fetch_one(db).await?;
    if valid {
        Ok(())
    } else {
        Err(DbError::NotFound("该素材版本不属于当前项目或已归档".into()))
    }
}

async fn insert_reference(
    db: &mut SqliteConnection,
    shot: &str,
    version: &str,
    role: &str,
    now: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO shot_asset_references(id,shot_id,asset_version_id,role,status,created_at)
         VALUES(?,?,?,?,'linked',?) ON CONFLICT(shot_id,asset_version_id,role) DO UPDATE SET status='linked'"
    ).bind(new_id()).bind(shot).bind(version).bind(role).bind(now).execute(db).await?;
    Ok(())
}

pub async fn link(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    shot_id: &str,
    req: Link,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let shot = load(&mut tx, project, shot_id).await?;
    let version = req.asset_version_id.trim();
    let role = req.role.trim();
    if !matches!(
        role,
        "reference" | "start_frame" | "end_frame" | "keyframe" | "storyboard" | "output"
    ) {
        return Err(DbError::Invalid("不支持的镜头素材用途".into()));
    }
    verify_version(&mut tx, user, project, version).await?;
    let now = Utc::now().to_rfc3339();
    insert_reference(&mut tx, shot_id, version, role, &now).await?;
    let reference: Reference = sqlx::query_as(&format!(
        "{REFERENCE} WHERE r.shot_id=? AND r.asset_version_id=? AND r.role=?"
    ))
    .bind(shot_id)
    .bind(version)
    .bind(role)
    .fetch_one(&mut *tx)
    .await?;
    stale(&mut tx, project, shot_id, &now).await?;
    invalidate(&mut tx, project, &shot.unit_id, &now).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(json!({"reference":reference}))
}

pub async fn unlink(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    shot_id: &str,
    reference: &str,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let shot = load(&mut tx, project, shot_id).await?;
    let result = sqlx::query("DELETE FROM shot_asset_references WHERE shot_id=? AND id=?")
        .bind(shot_id)
        .bind(reference)
        .execute(&mut *tx)
        .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::NotFound("镜头素材引用不存在".into()));
    }
    let now = Utc::now().to_rfc3339();
    stale(&mut tx, project, shot_id, &now).await?;
    invalidate(&mut tx, project, &shot.unit_id, &now).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(json!({"unlinked":true}))
}

// 只移除本次明确删除的镜头关系。模型任务、素材版本、媒体和其他章节的记录留在原处。
async fn remove(
    db: &mut SqliteConnection,
    project: &str,
    unit: &str,
    shot: Option<&str>,
) -> Result<()> {
    let target = "SELECT id FROM shots WHERE project_id=?1 AND coalesce(unit_id,'')=?2 AND (?3 IS NULL OR id=?3)";
    for (table, scoped) in [
        ("production_task_links", true),
        ("shot_artifacts", true),
        ("project_asset_candidates", true),
        ("shot_asset_references", false),
        ("shot_revisions", false),
    ] {
        let prefix = if scoped { "project_id=?1 AND " } else { "" };
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE {prefix}shot_id IN ({target})"
        ))
        .bind(project)
        .bind(unit)
        .bind(shot)
        .execute(&mut *db)
        .await?;
    }
    let result = sqlx::query(&format!("DELETE FROM shots WHERE id IN ({target})"))
        .bind(project)
        .bind(unit)
        .bind(shot)
        .execute(db)
        .await?;
    if shot.is_some() && result.rows_affected() != 1 {
        return Err(missing());
    }
    Ok(())
}

pub async fn delete(pool: &SqlitePool, user: &str, project: &str, shot_id: &str) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let shot = load(&mut tx, project, shot_id).await?;
    remove(&mut tx, project, &shot.unit_id, Some(shot_id)).await?;
    let remaining:Vec<(String,i64)>=sqlx::query_as(
        "SELECT id,coalesce(position,0) FROM shots WHERE project_id=? AND coalesce(unit_id,'')=? ORDER BY position,created_at,id"
    ).bind(project).bind(&shot.unit_id).fetch_all(&mut *tx).await?;
    for (position, (key, old)) in remaining.into_iter().enumerate() {
        if position as i64 != old {
            sqlx::query("UPDATE shots SET position=? WHERE project_id=? AND id=?")
                .bind(position as i64)
                .bind(project)
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
    }
    invalidate(&mut tx, project, &shot.unit_id, &Utc::now().to_rfc3339()).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(json!({"deleted":true}))
}

impl From<sqlx::Error> for ReplaceError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(DbError::Sqlx(error))
    }
}

impl Replace {
    fn payload(&self, unit: &str) -> Value {
        let entries=self.shots.iter().map(|entry|json!({
            "title":entry.title.trim(),"description":entry.description.trim(),"durationMs":entry.duration_ms,
            "revision":entry.revision,"assetVersionIds":entry.asset_version_ids.as_ref().filter(|v|!v.is_empty())
        })).collect::<Vec<_>>();
        json!({"unitId":unit,"shots":entries})
    }
}

pub async fn replace(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    unit: &str,
    input: Replace,
) -> std::result::Result<Value, ReplaceError> {
    if !(1..=200).contains(&input.shots.len()) {
        return Err(DbError::Invalid("章节分镜数量必须在 1 到 200 之间".into()).into());
    }
    if input.expected_revision <= 0 {
        return Err(DbError::Invalid("请刷新后再保存分镜".into()).into());
    }
    let payload = input.payload(unit);
    let task = input.source_task_id.trim();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    require_unit(&mut tx, project, unit).await?;
    // 操作号重放必须先于版本比较。上次成功写入本身就已使客户端的旧 revision 过期。
    if let Some(existing) =
        context::begin_apply(&mut tx, user, project, unit, task, "storyboard", &payload).await?
    {
        tx.commit().await?;
        return Ok(existing);
    }
    if let Some(mut expected) = input.expected_shot_ids {
        let current: Vec<String> =
            sqlx::query_scalar("SELECT id FROM shots WHERE project_id=? AND unit_id=? ORDER BY id")
                .bind(project)
                .bind(unit)
                .fetch_all(&mut *tx)
                .await?;
        expected.sort_unstable();
        if current != expected {
            return Err(ReplaceError::ShotsChanged);
        }
    }
    // 整个替换在同一个写事务中。单镜脚本与引用的任何变更都会递增项目 revision。
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM projects WHERE user_id=? AND id=?")
            .bind(user)
            .bind(project)
            .fetch_one(&mut *tx)
            .await?;
    if revision != input.expected_revision {
        return Err(ReplaceError::ProjectChanged);
    }
    remove(&mut tx, project, unit, None).await?;
    let now = Utc::now().to_rfc3339();
    let mut shots = Vec::with_capacity(input.shots.len());
    let mut verified = std::collections::HashSet::new();
    for (position, input) in input.shots.into_iter().enumerate() {
        let mut shot = Shot::fresh(project, unit, &now);
        shot.title = trimmed(&input.title);
        shot.description = trimmed(&input.description);
        if shot.title.is_empty() || shot.description.is_empty() || input.duration_ms < 0 {
            return Err(DbError::Invalid("分镜标题、描述或时长无效".into()).into());
        }
        shot.position = position as i64;
        shot.duration_ms = input.duration_ms;
        let (shot, _) = store(&mut tx, user, shot, &input.revision, true).await?;
        let mut seen = std::collections::HashSet::new();
        for raw in input.asset_version_ids.as_deref().unwrap_or_default() {
            let version = raw.trim();
            if version.is_empty() || !seen.insert(version) {
                continue;
            }
            if seen.len() > 6 {
                return Err(DbError::Invalid("单个分镜最多引用 6 个素材版本".into()).into());
            }
            if verified.insert(version.to_owned()) {
                verify_version(&mut tx, user, project, version).await?;
            }
            insert_reference(&mut tx, &shot.id, version, "reference", &now).await?;
        }
        shots.push(shot);
    }
    invalidate(&mut tx, project, unit, &now).await?;
    context::touch(&mut tx, user, project).await?;
    let output = json!({"shots":shots});
    context::finish_apply(
        &mut tx,
        user,
        project,
        unit,
        task,
        "storyboard",
        &payload,
        &output,
    )
    .await?;
    tx.commit().await?;
    Ok(output)
}
