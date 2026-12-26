//! 项目镜头使用稳定 ID 和单调递增的脚本版本，产物与其生成时的版本关联。
mod edit;
#[cfg(test)]
mod tests;
pub use edit::{
    CreateShot, Link, Replace, ReplaceError, RevisionInput, delete, link, replace, revise, save,
    unlink,
};

use crate::{
    DbError,
    repo_project_context::{owned, require_unit},
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection, SqlitePool};

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for sql in [
        "CREATE TABLE IF NOT EXISTS shots (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, unit_id TEXT NOT NULL DEFAULT '',
            current_revision_id TEXT NOT NULL DEFAULT '', title TEXT NOT NULL, description TEXT NOT NULL,
            position INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'draft', created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
        "CREATE INDEX IF NOT EXISTS idx_shots_project_unit_position ON shots(project_id,unit_id,position)",
        "CREATE TABLE IF NOT EXISTS shot_revisions (
            id TEXT PRIMARY KEY, shot_id TEXT NOT NULL, version INTEGER NOT NULL, plot_description TEXT NOT NULL,
            action TEXT NOT NULL DEFAULT '', dialogue TEXT NOT NULL DEFAULT '', shot_size TEXT NOT NULL DEFAULT '',
            camera_angle TEXT NOT NULL DEFAULT '', camera_movement TEXT NOT NULL DEFAULT '', duration_ms INTEGER NOT NULL DEFAULT 0,
            image_prompt TEXT NOT NULL DEFAULT '', video_prompt TEXT NOT NULL DEFAULT '', negative_prompt TEXT NOT NULL DEFAULT '',
            continuity_notes TEXT NOT NULL DEFAULT '', action_beats_json TEXT NOT NULL DEFAULT '[]',
            created_by TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_shot_revisions_version ON shot_revisions(shot_id,version)",
        "CREATE TABLE IF NOT EXISTS shot_artifacts (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, unit_id TEXT NOT NULL DEFAULT '', shot_id TEXT NOT NULL,
            revision_id TEXT DEFAULT '', task_id TEXT DEFAULT '', type TEXT NOT NULL, version INTEGER NOT NULL,
            resource_id TEXT DEFAULT '', status TEXT NOT NULL, selected INTEGER NOT NULL DEFAULT 0, metadata_json TEXT DEFAULT '{}',
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_shot_artifacts_version ON shot_artifacts(shot_id,type,version)",
        "CREATE INDEX IF NOT EXISTS idx_shot_artifacts_project_unit ON shot_artifacts(project_id,unit_id)",
        "CREATE INDEX IF NOT EXISTS idx_shot_artifacts_task_id ON shot_artifacts(task_id)",
        "CREATE INDEX IF NOT EXISTS idx_shot_artifacts_resource_id ON shot_artifacts(resource_id)",
        "CREATE TABLE IF NOT EXISTS shot_asset_references (
            id TEXT PRIMARY KEY,shot_id TEXT NOT NULL,asset_version_id TEXT NOT NULL,role TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'linked',created_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_shot_asset_reference_unique ON shot_asset_references(shot_id,asset_version_id,role)",
        "CREATE INDEX IF NOT EXISTS idx_shot_asset_references_asset_version_id ON shot_asset_references(asset_version_id)",
    ]{sqlx::query(sql).execute(&mut *tx).await?;}
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Shot {
    id: String,
    project_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    unit_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    current_revision_id: String,
    title: String,
    description: String,
    position: i64,
    duration_ms: i64,
    status: String,
    created_at: String,
    updated_at: String,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    id: String,
    shot_id: String,
    version: i64,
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
    action_beats_json: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    created_by: String,
    created_at: String,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Artifact {
    id: String,
    project_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    unit_id: String,
    shot_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    revision_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    task_id: String,
    #[serde(rename = "type")]
    kind: String,
    version: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    resource_id: String,
    status: String,
    selected: bool,
    metadata_json: String,
    created_at: String,
    updated_at: String,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Reference {
    id: String,
    shot_id: String,
    asset_version_id: String,
    role: String,
    status: String,
    created_at: String,
}

const SHOT:&str="SELECT s.id,s.project_id,coalesce(s.unit_id,'') unit_id,coalesce(s.current_revision_id,'') current_revision_id,
    coalesce(s.title,'') title,coalesce(s.description,'') description,coalesce(s.position,0) position,
    coalesce(s.duration_ms,0) duration_ms,coalesce(s.status,'draft') status,cast(s.created_at AS TEXT) created_at,
    cast(s.updated_at AS TEXT) updated_at FROM shots s";
const REFERENCE: &str = "SELECT r.id,r.shot_id,r.asset_version_id,r.role,r.status,cast(r.created_at AS TEXT) created_at FROM shot_asset_references r";

/// 与项目概览共享读取事务，防止新镜头与旧修订、旧产物混合展示。
pub async fn read_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: Option<&str>,
) -> Result<Value, DbError> {
    owned(db, user, project).await?;
    if let Some(unit) = unit {
        require_unit(db, project, unit).await?;
    }
    let scope = "LEFT JOIN project_units u ON u.project_id=s.project_id AND u.id=s.unit_id
        WHERE s.project_id=? AND (? IS NULL OR s.unit_id=?)";
    let order = "coalesce(u.position,-1),s.unit_id,s.position,s.created_at,s.id";
    let shots: Vec<Shot> = sqlx::query_as(&format!("{SHOT} {scope} ORDER BY {order}"))
        .bind(project)
        .bind(unit)
        .bind(unit)
        .fetch_all(&mut *db)
        .await?;
    let revisions:Vec<Revision>=sqlx::query_as(&format!(
        "SELECT r.id,r.shot_id,r.version,r.plot_description,coalesce(r.action,'') action,coalesce(r.dialogue,'') dialogue,
            coalesce(r.shot_size,'') shot_size,coalesce(r.camera_angle,'') camera_angle,coalesce(r.camera_movement,'') camera_movement,
            coalesce(r.duration_ms,0) duration_ms,coalesce(r.image_prompt,'') image_prompt,coalesce(r.video_prompt,'') video_prompt,
            coalesce(r.negative_prompt,'') negative_prompt,coalesce(r.continuity_notes,'') continuity_notes,
            coalesce(r.action_beats_json,'[]') action_beats_json,coalesce(r.created_by,'') created_by,cast(r.created_at AS TEXT) created_at
         FROM shot_revisions r JOIN shots s ON s.id=r.shot_id {scope} ORDER BY {order},r.version"
    )).bind(project).bind(unit).bind(unit).fetch_all(&mut *db).await?;
    let artifacts:Vec<Artifact>=sqlx::query_as(&format!(
        "SELECT a.id,a.project_id,coalesce(a.unit_id,'') unit_id,a.shot_id,coalesce(a.revision_id,'') revision_id,
            coalesce(a.task_id,'') task_id,a.type kind,a.version,coalesce(a.resource_id,'') resource_id,a.status,
            coalesce(a.selected,0) selected,coalesce(a.metadata_json,'{{}}') metadata_json,cast(a.created_at AS TEXT) created_at,
            cast(a.updated_at AS TEXT) updated_at
         FROM shot_artifacts a JOIN shots s ON s.id=a.shot_id AND s.project_id=a.project_id
         {scope} ORDER BY {order},a.type,a.version"
    )).bind(project).bind(unit).bind(unit).fetch_all(&mut *db).await?;
    let references: Vec<Reference> = sqlx::query_as(&format!(
        "{REFERENCE} JOIN shots s ON s.id=r.shot_id {scope} ORDER BY r.created_at,r.id"
    ))
    .bind(project)
    .bind(unit)
    .bind(unit)
    .fetch_all(&mut *db)
    .await?;
    Ok(
        json!({"shots":shots,"shotRevisions":revisions,"shotArtifacts":artifacts,"shotReferences":references}),
    )
}
