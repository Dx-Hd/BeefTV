//! 项目（`projects`）与分集/章节单元（`project_units`）Repository 实现（1:1 对齐 Go GORM 列名）。

use crate::models::{ProjectRow, ProjectUnitRow};
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

const PROJECT_SELECT: &str = "SELECT id, user_id, COALESCE(name, '') AS name, \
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

const UNIT_SELECT: &str = "SELECT u.id, u.project_id, COALESCE(u.parent_id, '') AS parent_id, \
    COALESCE(u.kind, 'episode') AS kind, COALESCE(u.title, '') AS title, \
    COALESCE(u.source_text, '') AS source_text, COALESCE(u.word_count, 0) AS word_count, \
    COALESCE(u.status, 'active') AS status, COALESCE(u.position, 0) AS position, \
    CAST(u.created_at AS TEXT) AS created_at, CAST(u.updated_at AS TEXT) AS updated_at \
    FROM project_units u INNER JOIN projects p ON p.id = u.project_id";

pub async fn list_projects(
    pool: &SqlitePool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<ProjectRow>, DbError> {
    let limit = limit.clamp(1, 500);
    let sql = format!("{PROJECT_SELECT} WHERE user_id = ? ORDER BY updated_at DESC LIMIT ?");
    let rows = sqlx::query_as::<_, ProjectRow>(&sql)
        .bind(user_id)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn get_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<ProjectRow>, DbError> {
    let sql = format!("{PROJECT_SELECT} WHERE id = ? AND user_id = ?");
    let row = sqlx::query_as::<_, ProjectRow>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

#[derive(Debug, Clone)]
pub struct CreateProjectInput {
    pub name: String,
    pub project_type: String,
    pub aspect_ratio: String,
    pub source_type: String,
    pub description: String,
    pub folder_id: String,
    pub cover_resource_id: String,
    pub style_preset_id: String,
    pub style_profile_json: String,
}

pub async fn create_project(
    pool: &SqlitePool,
    user_id: &str,
    input: CreateProjectInput,
) -> Result<ProjectRow, DbError> {
    let now = now_rfc3339();
    let row = ProjectRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        name: input.name,
        project_type: if input.project_type.trim().is_empty() {
            "short_drama".to_string()
        } else {
            input.project_type
        },
        aspect_ratio: if input.aspect_ratio.trim().is_empty() {
            "16:9".to_string()
        } else {
            input.aspect_ratio
        },
        source_type: if input.source_type.trim().is_empty() {
            "original".to_string()
        } else {
            input.source_type
        },
        description: input.description,
        folder_id: input.folder_id,
        cover_resource_id: input.cover_resource_id,
        style_preset_id: input.style_preset_id,
        style_profile_json: if input.style_profile_json.trim().is_empty() {
            "{}".to_string()
        } else {
            input.style_profile_json
        },
        default_image_model: String::new(),
        default_video_model: String::new(),
        status: "active".to_string(),
        revision: 1,
        created_at: now.clone(),
        updated_at: now,
    };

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
    .execute(pool)
    .await?;

    Ok(row)
}

#[derive(Debug, Clone, Default)]
pub struct UpdateProjectInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub folder_id: Option<String>,
    pub cover_resource_id: Option<String>,
    pub style_preset_id: Option<String>,
    pub style_profile_json: Option<String>,
    pub status: Option<String>,
}

pub async fn update_project(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    input: UpdateProjectInput,
) -> Result<Option<ProjectRow>, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE projects SET \
         name = COALESCE(?, name), \
         description = COALESCE(?, description), \
         folder_id = COALESCE(?, folder_id), \
         cover_resource_id = COALESCE(?, cover_resource_id), \
         style_preset_id = COALESCE(?, style_preset_id), \
         style_profile_json = COALESCE(?, style_profile_json), \
         status = COALESCE(?, status), \
         revision = revision + 1, \
         updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(&input.name)
    .bind(&input.description)
    .bind(&input.folder_id)
    .bind(&input.cover_resource_id)
    .bind(&input.style_preset_id)
    .bind(&input.style_profile_json)
    .bind(&input.status)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get_project(pool, user_id, id).await
}

pub async fn delete_project(pool: &SqlitePool, user_id: &str, id: &str) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let owned: Option<String> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    if owned.is_none() {
        return Ok(false);
    }
    sqlx::query("DELETE FROM project_units WHERE project_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM canvas_unit_links WHERE project_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let res = sqlx::query("DELETE FROM projects WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_project_units(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
) -> Result<Vec<ProjectUnitRow>, DbError> {
    let sql = format!(
        "{UNIT_SELECT} WHERE p.user_id = ? AND u.project_id = ? ORDER BY u.position ASC, u.created_at ASC"
    );
    let rows = sqlx::query_as::<_, ProjectUnitRow>(&sql)
        .bind(user_id)
        .bind(project_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn get_project_unit(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
    unit_id: &str,
) -> Result<Option<ProjectUnitRow>, DbError> {
    let sql = format!("{UNIT_SELECT} WHERE u.id = ? AND u.project_id = ? AND p.user_id = ?");
    let row = sqlx::query_as::<_, ProjectUnitRow>(&sql)
        .bind(unit_id)
        .bind(project_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

#[derive(Debug, Clone)]
pub struct CreateProjectUnitInput {
    pub parent_id: String,
    pub kind: String,
    pub title: String,
    pub source_text: String,
    pub position: i64,
}

pub async fn create_project_unit(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
    input: CreateProjectUnitInput,
) -> Result<ProjectUnitRow, DbError> {
    let owned: Option<String> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id = ? AND user_id = ?")
            .bind(project_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    if owned.is_none() {
        return Err(DbError::NotFound("项目不存在".to_string()));
    }

    let now = now_rfc3339();
    let word_count = input.source_text.trim().chars().count() as i64;
    let row = ProjectUnitRow {
        id: Uuid::new_v4().to_string(),
        project_id: project_id.to_string(),
        parent_id: input.parent_id,
        kind: if input.kind.trim().is_empty() {
            "episode".to_string()
        } else {
            input.kind
        },
        title: input.title,
        source_text: input.source_text,
        word_count,
        status: "active".to_string(),
        position: input.position,
        created_at: now.clone(),
        updated_at: now,
    };

    sqlx::query(
        "INSERT INTO project_units \
         (id, project_id, parent_id, kind, title, source_text, word_count, status, position, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.project_id)
    .bind(&row.parent_id)
    .bind(&row.kind)
    .bind(&row.title)
    .bind(&row.source_text)
    .bind(row.word_count)
    .bind(&row.status)
    .bind(row.position)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;

    Ok(row)
}

#[derive(Debug, Clone, Default)]
pub struct UpdateProjectUnitInput {
    pub title: Option<String>,
    pub source_text: Option<String>,
    pub position: Option<i64>,
    pub status: Option<String>,
}

pub async fn update_project_unit(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
    unit_id: &str,
    input: UpdateProjectUnitInput,
) -> Result<Option<ProjectUnitRow>, DbError> {
    let Some(mut row) = get_project_unit(pool, user_id, project_id, unit_id).await? else {
        return Ok(None);
    };
    if let Some(v) = input.title {
        row.title = v;
    }
    if let Some(v) = input.source_text {
        row.word_count = v.trim().chars().count() as i64;
        row.source_text = v;
    }
    if let Some(v) = input.position {
        row.position = v;
    }
    if let Some(v) = input.status {
        row.status = v;
    }
    row.updated_at = now_rfc3339();

    sqlx::query(
        "UPDATE project_units SET title = ?, source_text = ?, word_count = ?, status = ?, \
         position = ?, updated_at = ? WHERE id = ? AND project_id = ?",
    )
    .bind(&row.title)
    .bind(&row.source_text)
    .bind(row.word_count)
    .bind(&row.status)
    .bind(row.position)
    .bind(&row.updated_at)
    .bind(unit_id)
    .bind(project_id)
    .execute(pool)
    .await?;

    Ok(Some(row))
}

pub async fn delete_project_unit(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
    unit_id: &str,
) -> Result<bool, DbError> {
    let existing = get_project_unit(pool, user_id, project_id, unit_id).await?;
    if existing.is_none() {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM canvas_unit_links WHERE project_id = ? AND unit_id = ?")
        .bind(project_id)
        .bind(unit_id)
        .execute(&mut *tx)
        .await?;
    let res = sqlx::query("DELETE FROM project_units WHERE id = ? AND project_id = ?")
        .bind(unit_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(res.rows_affected() > 0)
}
