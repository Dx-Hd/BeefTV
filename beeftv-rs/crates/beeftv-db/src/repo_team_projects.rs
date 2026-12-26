//! 团队画布只能访问已绑定项目，资产、媒体、画板及回执均按当前团队核对。
pub mod archive;
pub(crate) mod character;
mod copy;
pub mod drawings;
mod schema;
pub use character::{Change, character, character_in, characters, edit_character, voices};
pub use drawings::{copy_canvas, copy_status, drawing, save_drawing};
pub use schema::ensure_schema;

use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("团队项目、画布或所选内容不存在")]
    NotFound,
    #[error("{0}")]
    Conflict(&'static str),
    #[error("源画布或绘图已变化，请重新核对后复制")]
    SourceChanged,
    #[error("团队文档格式错误")]
    Json(#[from] serde_json::Error),
    #[error("读取或保存团队项目失败")]
    Sql(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, ProjectError>;

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty()
        && id.trim() == id
        && id.chars().count() <= 80
        && !id.chars().any(char::is_control)
        && !id.contains(['/', '\\'])
}

async fn linked(
    db: &mut SqliteConnection,
    team: &str,
    canvas: &str,
    project: &str,
    write: bool,
) -> Result<Value> {
    if !valid_id(canvas) || !valid_id(project) {
        return Err(ProjectError::Invalid("请提供画布和项目编号"));
    }
    let row=sqlx::query(
        "SELECT p.name,p.status,p.revision,COALESCE(p.style_preset_id,'') preset,COALESCE(p.style_profile_json,'') profile
         FROM projects p JOIN canvas_projects c ON p.id=c.project_id AND p.user_id=c.user_id
         WHERE p.user_id=? AND p.id=? AND c.id=?",
    ).bind(team).bind(project).bind(canvas).fetch_optional(db).await?.ok_or(ProjectError::NotFound)?;
    let status: String = row.try_get("status")?;
    if write && status != "active" {
        return Err(ProjectError::Conflict("项目已归档，不能修改"));
    }
    Ok(
        json!({"id":project,"name":row.try_get::<String,_>("name")?,"status":status,
        "revision":row.try_get::<i64,_>("revision")?,"stylePresetId":row.try_get::<String,_>("preset")?,
        "styleProfileJson":row.try_get::<String,_>("profile")?}),
    )
}

async fn media(db: &mut SqliteConnection, team: &str, id: &str, kind: &str) -> Result<String> {
    sqlx::query_scalar(
        "SELECT mime_type FROM resources WHERE id=? AND user_id=? AND kind=? AND status='ready'",
    )
    .bind(id)
    .bind(team)
    .bind(kind)
    .fetch_optional(db)
    .await?
    .ok_or(ProjectError::NotFound)
}

async fn project_assets(
    db: &mut SqliteConnection,
    team: &str,
    project: &str,
) -> Result<Vec<Value>> {
    let rows=sqlx::query(
        "SELECT a.id,a.title,a.kind,a.category,a.status,COALESCE(a.primary_version_id,'') version_id,
         (SELECT COUNT(*) FROM asset_versions v WHERE v.asset_id=a.id) versions,
         COALESCE(l.folder_id,'') folder,COALESCE(l.position,0) position,CAST(a.updated_at AS TEXT) updated,
         r.id resource_id,r.duration_ms duration_ms
         FROM project_asset_links l JOIN assets a ON a.id=l.asset_id AND a.user_id=?
         LEFT JOIN resources r ON r.id=substr(json_extract(a.payload_json,'$.data.storageKey'),10)
           AND json_extract(a.payload_json,'$.data.storageKey') LIKE 'resource:%'
           AND r.user_id=a.user_id AND r.kind=a.kind AND r.status='ready'
         WHERE l.project_id=? ORDER BY l.position,l.created_at,a.id",
    ).bind(team).bind(project).fetch_all(db).await?;
    let mut items = Vec::new();
    for row in rows {
        let mut item = json!({"id":row.try_get::<String,_>("id")?,"title":row.try_get::<String,_>("title")?,
            "mediaType":row.try_get::<String,_>("kind")?,"category":row.try_get::<String,_>("category")?,
            "status":row.try_get::<String,_>("status")?,"primaryVersionId":row.try_get::<String,_>("version_id")?,
            "versionCount":row.try_get::<i64,_>("versions")?,"usages":[],"folderId":row.try_get::<String,_>("folder")?,
            "position":row.try_get::<i64,_>("position")?,"updatedAt":row.try_get::<String,_>("updated")?});
        if let Some(id) = row.try_get::<Option<String>, _>("resource_id")? {
            item["storageKey"] = json!(format!("resource:{id}"));
            item["durationMs"] = json!(row.try_get::<Option<i64>, _>("duration_ms")?);
        }
        items.push(item);
    }
    Ok(items)
}

pub async fn detail(pool: &SqlitePool, team: &str, canvas: &str, project: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let info = linked(&mut tx, team, canvas, project, false).await?;
    let units=sqlx::query_as::<_,crate::models::ProjectUnitRow>(
        "SELECT id,project_id,COALESCE(parent_id,'') parent_id,kind,title,'' source_text,word_count,status,position,
         CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at
         FROM project_units WHERE project_id=? ORDER BY position,id",
    ).bind(project).fetch_all(&mut *tx).await?;
    let assets = project_assets(&mut tx, team, project).await?;
    let folders:Vec<sqlx::types::Json<Value>>=sqlx::query_scalar(
        "SELECT json_object('id',id,'projectId',project_id,'parentId',parent_id,'name',name,'style',style,
            'theme',theme,'position',position,'createdAt',created_at,'updatedAt',updated_at)
         FROM project_asset_folders WHERE project_id=? ORDER BY position,id",
    ).bind(project).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"project":info,"assets":assets,"units":units,"assetFolders":folders}))
}

pub async fn unit(
    pool: &SqlitePool,
    team: &str,
    canvas: &str,
    project: &str,
    id: &str,
) -> Result<Value> {
    let mut tx = pool.begin().await?;
    linked(&mut tx, team, canvas, project, false).await?;
    let unit=sqlx::query_as::<_,crate::models::ProjectUnitRow>(
        "SELECT id,project_id,COALESCE(parent_id,'') parent_id,kind,title,COALESCE(source_text,'') source_text,
         word_count,status,position,CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at
         FROM project_units WHERE project_id=? AND id=?",
    ).bind(project).bind(id).fetch_optional(&mut *tx).await?.ok_or(ProjectError::NotFound)?;
    tx.commit().await?;
    Ok(json!({"unit":unit}))
}

pub async fn update_style(
    pool: &SqlitePool,
    team: &str,
    canvas: &str,
    project: &str,
    revision: i64,
    preset: &str,
    profile: &str,
) -> Result<Value> {
    if !(1..9_007_199_254_740_991).contains(&revision) || preset.chars().count() > 64 {
        return Err(ProjectError::Invalid("画风参数或项目版本无效"));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    linked(&mut tx, team, canvas, project, true).await?;
    let updated=sqlx::query(
        "UPDATE projects SET style_preset_id=?,style_profile_json=?,revision=revision+1,updated_at=?
         WHERE id=? AND user_id=? AND revision=?",
    ).bind(preset).bind(profile).bind(Utc::now().to_rfc3339()).bind(project).bind(team).bind(revision).execute(&mut *tx).await?;
    if updated.rows_affected() != 1 {
        return Err(ProjectError::Conflict("项目版本已变化，请刷新后重试"));
    }
    let result = linked(&mut tx, team, canvas, project, false).await?;
    tx.commit().await?;
    Ok(json!({"project":result}))
}
