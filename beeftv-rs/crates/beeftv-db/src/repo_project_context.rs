//! 项目写入与画布归属共用同一工作区校验，并在写事务内更新版本。
mod prompts;
mod receipts;
use crate::{DbError, models::ProjectRow, repo_projects::PROJECT_SELECT};
use chrono::Utc;
pub(crate) use prompts::prepare;
pub use receipts::{begin_apply, finish_apply, receipts};
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

pub(crate) async fn align_payload(
    db: &mut SqliteConnection,
    doc: String,
    project: &str,
) -> Result<String> {
    // workspaceProjectId 是工作区的多画布分组。只有 project_id 列能建立业务项目关系。
    if project.is_empty() && !doc.contains("projectId") {
        return Ok(doc);
    }
    let payload = payload_sql("?1", "?2");
    sqlx::query_scalar(&format!(
        "SELECT {payload} WHERE json_valid(?1) AND json_type(?1)='object'"
    ))
    .bind(doc)
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| DbError::Invalid("画布文档无效".into()))
}

type Result<T> = std::result::Result<T, DbError>;

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin().await?;
    for statement in [
        "CREATE TABLE IF NOT EXISTS agent_op_records (
            user_id TEXT NOT NULL, op_id TEXT NOT NULL, op TEXT NOT NULL, payload_hash TEXT NOT NULL,
            status TEXT NOT NULL, result_json TEXT NOT NULL, turn_id TEXT NOT NULL DEFAULT '',
            caller_kind TEXT NOT NULL DEFAULT '',client_id TEXT NOT NULL DEFAULT '',client_label TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL, PRIMARY KEY(user_id,op_id))",
        "CREATE INDEX IF NOT EXISTS idx_project_canvas_owner ON canvas_projects(user_id,project_id,updated_at)",
        "CREATE INDEX IF NOT EXISTS idx_projects_list_recent ON projects(user_id,julianday(updated_at) DESC,updated_at DESC,id)",
        "CREATE INDEX IF NOT EXISTS idx_project_unit_progress ON project_units(project_id,status)",
        "CREATE INDEX IF NOT EXISTS idx_project_units_canvas ON canvas_unit_links(project_id,unit_id,canvas_id)",
        "CREATE INDEX IF NOT EXISTS idx_project_task_scope ON tasks(user_id,project_id,status)"
    ]{
        sqlx::query(statement).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn owned(db: &mut SqliteConnection, user: &str, project: &str) -> Result<ProjectRow> {
    if user.trim().is_empty() || project.trim().is_empty() {
        return Err(DbError::NotFound("项目不存在".into()));
    }
    sqlx::query_as(&format!("{PROJECT_SELECT} WHERE user_id=? AND id=?"))
        .bind(user)
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| DbError::NotFound("项目不存在".into()))
}

pub async fn active(db: &mut SqliteConnection, user: &str, project: &str) -> Result<()> {
    let project = owned(db, user, project).await?;
    if project.status != "active" {
        return Err(DbError::Conflict("项目已归档，请先恢复项目".into()));
    }
    Ok(())
}

pub async fn touch(db: &mut SqliteConnection, user: &str, project: &str) -> Result<()> {
    let rows = sqlx::query(
        "UPDATE projects SET updated_at=?,revision=revision+1 WHERE user_id=? AND id=?",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(user)
    .bind(project)
    .execute(db)
    .await?;
    if rows.rows_affected() != 1 {
        return Err(DbError::NotFound("项目不存在".into()));
    }
    Ok(())
}

pub async fn require_unit(db: &mut SqliteConnection, project: &str, unit: &str) -> Result<()> {
    if unit.is_empty()
        || !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM project_units WHERE project_id=? AND id=?)",
        )
        .bind(project)
        .bind(unit)
        .fetch_one(db)
        .await?
    {
        return Err(DbError::NotFound("当前项目中没有该章节".into()));
    }
    Ok(())
}

// 项目归属以表列为准。历史快照和旧草稿不得重新挂上已解除的关联。
pub(crate) fn payload_sql(doc: &'static str, project: &'static str) -> String {
    format!("CASE WHEN coalesce({project},'')='' THEN
        CASE WHEN coalesce(json_extract({doc},'$.projectId'),'')<>'' THEN json_remove({doc},'$.projectId','$.workspaceProjectId')
             WHEN instr({doc},'projectId') THEN json_remove({doc},'$.projectId') ELSE {doc} END
        ELSE json_set(json_remove({doc},'$.workspaceProjectId'),'$.projectId',{project}) END")
}

pub(crate) async fn write_relation(
    db: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    project: &str,
) -> Result<()> {
    let stamp = Utc::now().to_rfc3339();
    // 只改归属和时间戳，避免往返序列化造成时间线或笔画的数字精度损失。
    let payload = payload_sql("json_set(payload_json,'$.updatedAt',?2)", "?1");
    let result=sqlx::query(&format!("UPDATE canvas_projects SET project_id=?1,updated_at=?2,revision=revision+1,
        payload_json={payload}
        WHERE user_id=?3 AND id=?4 AND json_valid(payload_json) AND json_type(payload_json)='object'"))
        .bind(project).bind(stamp).bind(user).bind(canvas).execute(&mut *db).await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("画布内容无效，未修改项目归属".into()));
    }
    let bytes: i64 = sqlx::query_scalar("SELECT length(CAST(payload_json AS BLOB)) FROM canvas_projects WHERE user_id=? AND id=?")
        .bind(user).bind(canvas).fetch_one(&mut *db).await?;
    crate::repo_user_data::check_size(db, bytes as usize).await?;
    Ok(())
}

pub async fn link_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    canvas: &str,
    unit: &str,
    role: &str,
) -> Result<Value> {
    active(db, user, project).await?;
    require_unit(db, project, unit).await?;
    let role = if role.trim().is_empty() {
        "storyboard"
    } else {
        role.trim()
    };
    if role.len() > 80 || role.chars().any(char::is_control) || canvas.trim().is_empty() {
        return Err(DbError::Invalid("画布或关联角色无效".into()));
    }
    let old: String = sqlx::query_scalar(
        "SELECT coalesce(project_id,'') FROM canvas_projects WHERE id=? AND user_id=?",
    )
    .bind(canvas)
    .bind(user)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    let existing: Option<(String, String, String)> = sqlx::query_as(
        "SELECT id,role,CAST(created_at AS TEXT) FROM canvas_unit_links
        WHERE project_id=? AND canvas_id=? AND unit_id=?",
    )
    .bind(project)
    .bind(canvas)
    .bind(unit)
    .fetch_optional(&mut *db)
    .await?;
    let unchanged = existing
        .as_ref()
        .is_some_and(|(_, original, _)| original == role)
        && old == project;
    let (id, _, created) = existing.unwrap_or_else(|| {
        (
            Uuid::new_v4().to_string(),
            String::new(),
            Utc::now().to_rfc3339(),
        )
    });
    if !unchanged {
        if !old.is_empty() && old != project {
            active(db, user, &old).await?;
            sqlx::query("DELETE FROM canvas_unit_links WHERE project_id=? AND canvas_id=?")
                .bind(&old)
                .bind(canvas)
                .execute(&mut *db)
                .await?;
            touch(db, user, &old).await?;
        }
        write_relation(db, user, canvas, project).await?;
        sqlx::query("INSERT INTO canvas_unit_links(id,project_id,canvas_id,unit_id,role,created_at) VALUES(?,?,?,?,?,?)
            ON CONFLICT(project_id,canvas_id,unit_id) DO UPDATE SET role=excluded.role")
            .bind(&id).bind(project).bind(canvas).bind(unit).bind(role).bind(&created).execute(&mut *db).await?;
        touch(db, user, project).await?;
    }
    Ok(
        json!({"id":id,"projectId":project,"canvasId":canvas,"unitId":unit,"role":role,"createdAt":created}),
    )
}

pub async fn link(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    canvas: &str,
    unit: &str,
    role: &str,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let value = link_in(&mut tx, user, project, canvas, unit, role).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn unlink(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    canvas: &str,
    unit: Option<&str>,
) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    active(&mut tx, user, project).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE id=? AND user_id=? AND project_id=?)",
    )
    .bind(canvas)
    .bind(user)
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Err(DbError::NotFound("画布不属于当前项目".into()));
    }
    let rows=sqlx::query("DELETE FROM canvas_unit_links WHERE project_id=?1 AND canvas_id=?2 AND (?3 IS NULL OR unit_id=?3)")
        .bind(project).bind(canvas).bind(unit).execute(&mut *tx).await?;
    if unit.is_none() {
        write_relation(&mut tx, user, canvas, "").await?;
    } else if rows.rows_affected() != 1 {
        return Err(DbError::NotFound("没有该章节关联".into()));
    }
    touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(())
}
