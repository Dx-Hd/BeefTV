//! 项目（`projects`）与分集/章节单元（`project_units`）Repository 实现（1:1 对齐 Go GORM 列名）。

use crate::models::{ProjectRow, ProjectUnitRow};
use crate::{DbError, repo_project_context as context};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqliteConnection;

mod read;
mod units;
pub use read::*;
pub use units::*;
type Result<T> = std::result::Result<T, DbError>;

use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub(crate) const PROJECT_SELECT: &str = "SELECT id, user_id, COALESCE(name, '') AS name, \
    COALESCE(type, 'short_drama') AS project_type, \
    COALESCE(aspect_ratio, '16:9') AS aspect_ratio, \
    COALESCE(source_type, 'original') AS source_type, \
    COALESCE(description, '') AS description, \
    COALESCE(folder_id, '') AS folder_id, \
    COALESCE(cover_resource_id, '') AS cover_resource_id, \
    COALESCE(style_preset_id, '') AS style_preset_id, \
    COALESCE(style_profile_json, '{}') AS style_profile_json, \
    COALESCE(default_image_model, '') AS default_image_model, \
    COALESCE(default_video_model, '') AS default_video_model, \
    COALESCE(status, 'active') AS status, \
    COALESCE(revision, 1) AS revision, \
    CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
    FROM projects";

pub async fn list_projects(
    pool: &SqlitePool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<ProjectRow>> {
    let limit = limit.clamp(1, 500);
    let sql = format!("{PROJECT_SELECT} WHERE user_id = ? ORDER BY updated_at DESC LIMIT ?");
    let rows = sqlx::query_as::<_, ProjectRow>(&sql)
        .bind(user_id)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn get_project(pool: &SqlitePool, user_id: &str, id: &str) -> Result<Option<ProjectRow>> {
    let sql = format!("{PROJECT_SELECT} WHERE id = ? AND user_id = ?");
    let row = sqlx::query_as::<_, ProjectRow>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CreateProjectInput {
    pub name: String,
    #[serde(rename = "type")]
    pub project_type: String,
    pub aspect_ratio: String,
    pub source_type: String,
    pub description: String,
    pub folder_id: String,
    pub cover_resource_id: String,
    pub style_preset_id: String,
    pub style_profile_json: String,
}

fn nonempty(s: &str, default: &str) -> String {
    if s.trim().is_empty() {
        default.to_owned()
    } else {
        s.trim().to_owned()
    }
}

fn initial(user: &str, input: CreateProjectInput) -> ProjectRow {
    let now = now_rfc3339();
    ProjectRow {
        id: Uuid::new_v4().to_string(),
        user_id: user.into(),
        name: input.name.trim().to_owned(),
        project_type: nonempty(&input.project_type, "short-drama"),
        aspect_ratio: nonempty(&input.aspect_ratio, "9:16"),
        source_type: nonempty(&input.source_type, "blank"),
        description: input.description.trim().to_owned(),
        folder_id: input.folder_id.trim().to_owned(),
        cover_resource_id: input.cover_resource_id.trim().to_owned(),
        style_preset_id: input.style_preset_id.trim().to_owned(),
        style_profile_json: input.style_profile_json,
        default_image_model: String::new(),
        default_video_model: String::new(),
        status: "active".into(),
        revision: 1,
        created_at: now.clone(),
        updated_at: now,
    }
}

async fn validate(db: &mut SqliteConnection, row: &ProjectRow) -> Result<()> {
    if row.user_id.trim().is_empty() {
        return Err(DbError::Forbidden("缺少工作区".into()));
    }
    if row.name.trim().is_empty() {
        return Err(DbError::Invalid("项目名称不能为空".into()));
    }
    if row.default_image_model.len() > 500 || row.default_video_model.len() > 500 {
        return Err(DbError::Invalid("项目默认模型标识过长".into()));
    }
    if !matches!(row.status.as_str(), "active" | "archived") {
        return Err(DbError::Invalid("不支持的项目状态".into()));
    }
    if !row.folder_id.is_empty()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM project_folders WHERE id=? AND user_id=?)",
        )
        .bind(&row.folder_id)
        .bind(&row.user_id)
        .fetch_one(&mut *db)
        .await?
    {
        return Err(DbError::Invalid(
            "项目文件夹不存在或不属于当前工作区".into(),
        ));
    }
    if !row.cover_resource_id.is_empty()&&!sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE id=? AND user_id=? AND kind='image' AND status='ready')")
        .bind(&row.cover_resource_id).bind(&row.user_id).fetch_one(&mut *db).await?{
        return Err(DbError::Invalid("项目主图必须是当前工作区已就绪的图片".into()))
    }
    if !row.style_profile_json.trim().is_empty() {
        let v: Value = serde_json::from_str(&row.style_profile_json)
            .map_err(|_| DbError::Invalid("项目画风格式无效".into()))?;
        if !v.is_object()
            || v["presetId"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != row.style_preset_id)
        {
            return Err(DbError::Invalid("项目画风与预设不匹配".into()));
        }
    }
    Ok(())
}

async fn insert_project(db: &mut SqliteConnection, row: &ProjectRow) -> Result<()> {
    validate(db, row).await?;
    sqlx::query(
        "INSERT INTO projects \
         (id, user_id, name, type, aspect_ratio, source_type, description, folder_id, \
          cover_resource_id, style_preset_id, style_profile_json, default_image_model, \
          default_video_model, status, revision, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.name)
    .bind(&row.project_type)
    .bind(&row.aspect_ratio)
    .bind(&row.source_type)
    .bind(&row.description)
    .bind(&row.folder_id)
    .bind(&row.cover_resource_id)
    .bind(&row.style_preset_id)
    .bind(&row.style_profile_json)
    .bind(&row.default_image_model)
    .bind(&row.default_video_model)
    .bind(&row.status)
    .bind(row.revision)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(db)
    .await
    .map_err(|err| crate::repo_team_canvas::unique_conflict(err.into(), "项目名称已存在"))?;

    Ok(())
}

// 团队工作区沿用独立的模板运行入口，个人项目在创建事务中同时创建默认制作流程。
pub async fn create_project(
    pool: &SqlitePool,
    user: &str,
    input: CreateProjectInput,
) -> Result<ProjectRow> {
    let row = initial(user, input);
    let mut db = pool.acquire().await?;
    insert_project(&mut db, &row).await?;
    Ok(row)
}

pub async fn create_production_project(
    pool: &SqlitePool,
    user: &str,
    input: CreateProjectInput,
    image: &str,
    video: &str,
) -> Result<ProjectRow> {
    let mut row = initial(user, input);
    row.default_image_model = image.trim().into();
    row.default_video_model = video.trim().into();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    insert_project(&mut tx, &row).await?;
    crate::repo_project_workflows::seed(&mut tx, user, &row.id).await?;
    tx.commit().await?;
    Ok(row)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateProjectInput {
    #[serde(alias = "title")]
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub project_type: Option<String>,
    pub aspect_ratio: Option<String>,
    pub source_type: Option<String>,
    pub description: Option<String>,
    pub folder_id: Option<String>,
    pub cover_resource_id: Option<String>,
    pub style_preset_id: Option<String>,
    pub style_profile_json: Option<String>,
    pub default_image_model: Option<String>,
    pub default_video_model: Option<String>,
    pub status: Option<String>,
    #[serde(alias = "expectedRevision")]
    pub revision: Option<i64>,
}

pub async fn update_project(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    input: UpdateProjectInput,
) -> Result<ProjectRow> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut row = context::owned(&mut tx, user, id).await?;
    if let Some(expected) = input.revision
        && expected != row.revision
    {
        return Err(DbError::RevisionConflict {
            expected,
            actual: row.revision,
        });
    }
    for (value, target) in [
        (input.name, &mut row.name),
        (input.project_type, &mut row.project_type),
        (input.aspect_ratio, &mut row.aspect_ratio),
        (input.source_type, &mut row.source_type),
        (input.description, &mut row.description),
        (input.folder_id, &mut row.folder_id),
        (input.cover_resource_id, &mut row.cover_resource_id),
        (input.style_preset_id, &mut row.style_preset_id),
        (input.style_profile_json, &mut row.style_profile_json),
        (input.default_image_model, &mut row.default_image_model),
        (input.default_video_model, &mut row.default_video_model),
        (input.status, &mut row.status),
    ] {
        if let Some(next) = value {
            *target = next.trim().to_owned()
        }
    }
    validate(&mut tx, &row).await?;
    row.updated_at = now_rfc3339();
    let updated=sqlx::query("UPDATE projects SET name=?,type=?,aspect_ratio=?,source_type=?,description=?,folder_id=?,
        cover_resource_id=?,style_preset_id=?,style_profile_json=?,default_image_model=?,default_video_model=?,
        status=?,updated_at=?,revision=revision+1 WHERE user_id=? AND id=? AND revision=?")
        .bind(&row.name).bind(&row.project_type).bind(&row.aspect_ratio).bind(&row.source_type).bind(&row.description)
        .bind(&row.folder_id).bind(&row.cover_resource_id).bind(&row.style_preset_id).bind(&row.style_profile_json)
        .bind(&row.default_image_model).bind(&row.default_video_model).bind(&row.status).bind(&row.updated_at)
        .bind(user).bind(id).bind(row.revision).execute(&mut *tx).await
        .map_err(|e|crate::repo_team_canvas::unique_conflict(e.into(),"项目名称已存在"))?;
    if updated.rows_affected() != 1 {
        return Err(DbError::Conflict("项目已变化，请刷新后再试".into()));
    }
    row.revision += 1;
    tx.commit().await?;
    Ok(row)
}

pub async fn duplicate_project(pool: &SqlitePool, user: &str, id: &str) -> Result<ProjectRow> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut row = context::owned(&mut tx, user, id).await?;
    let mut chapters = units::units_in(&mut tx, user, id, true).await?;
    let base = format!("{} 副本", row.name.trim());
    row.id = Uuid::new_v4().to_string();
    row.name = base.clone();
    let mut suffix = 2;
    while sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE user_id=? AND name=?)",
    )
    .bind(user)
    .bind(&row.name)
    .fetch_one(&mut *tx)
    .await?
    {
        row.name = format!("{base} {suffix}");
        suffix += 1;
    }
    row.status = "active".into();
    row.revision = 1;
    row.created_at = now_rfc3339();
    row.updated_at = row.created_at.clone();
    insert_project(&mut tx, &row).await?;
    let ids = chapters
        .iter()
        .map(|u| (u.id.clone(), Uuid::new_v4().to_string()))
        .collect::<std::collections::HashMap<_, _>>();
    for chapter in &mut chapters {
        chapter.project_id = row.id.clone();
        chapter.id = ids[&chapter.id].clone();
        chapter.parent_id = ids.get(&chapter.parent_id).cloned().unwrap_or_default();
        units::insert_unit(&mut tx, chapter).await?;
    }
    tx.commit().await?;
    Ok(row)
}

async fn remove_production(
    db: &mut SqliteConnection,
    project: &str,
    unit: Option<&str>,
) -> Result<()> {
    crate::repo_project_workflows::remove_in(db, project, unit).await?;
    for table in ["shot_asset_references", "shot_revisions"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE shot_id IN (SELECT id FROM shots WHERE project_id=?1 AND (?2 IS NULL OR unit_id=?2))"))
            .bind(project).bind(unit).execute(&mut *db).await?;
    }
    for table in [
        "canvas_unit_links",
        "shot_artifacts",
        "project_asset_candidates",
        "shots",
    ] {
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE project_id=?1 AND (?2 IS NULL OR unit_id=?2)"
        ))
        .bind(project)
        .bind(unit)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

pub async fn delete_project(pool: &SqlitePool, user: &str, id: &str) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::owned(&mut tx, user, id).await?;
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=?1
        AND status IN ('queued','running','text_replay','held') AND
        (project_id=?2 OR project_id IN (SELECT id FROM canvas_projects WHERE user_id=?1 AND project_id=?2)
         OR CASE WHEN json_valid(input_json) THEN input_json->>'$.metadata.domainProjectId'=?2 ELSE 0 END))")
        .bind(user).bind(id).fetch_one(&mut *tx).await?;
    if busy {
        return Err(DbError::Conflict(
            "项目仍有进行中的任务，请等待或取消后再删除".into(),
        ));
    }
    let canvases: Vec<String> =
        sqlx::query_scalar("SELECT id FROM canvas_projects WHERE project_id=? AND user_id=?")
            .bind(id)
            .bind(user)
            .fetch_all(&mut *tx)
            .await?;
    for canvas in canvases {
        context::write_relation(&mut tx, user, &canvas, "").await?;
    }
    remove_production(&mut tx, id, None).await?;
    for table in [
        "project_asset_links",
        "project_asset_folders",
        "project_units",
    ] {
        sqlx::query(&format!("DELETE FROM {table} WHERE project_id=?"))
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let deleted = sqlx::query("DELETE FROM projects WHERE user_id=? AND id=?")
        .bind(user)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(deleted.rows_affected() == 1)
}
