//! 受理与渲染使用同一归属检查。只信任工作区资源行，路径和对象存储信息不得由时间线提供。
use crate::{
    DbError,
    models::{ResourceRow, TaskRow},
    repo_project_context,
    repo_resources::{
        CreateResourceInput, RESOURCE_SELECT, UploadCommit, UploadSource, create_resource_in,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::BTreeMap;

type Sources = BTreeMap<String, ResourceRow>;

/// 没有关联项目的独立任务允许省略 scope。画布关联项目时还需检查项目未归档。
pub async fn require_scope_in(
    db: &mut SqliteConnection,
    user: &str,
    scope: &str,
) -> Result<(), DbError> {
    if user.trim().is_empty() {
        return Err(DbError::Forbidden("缺少工作区身份".into()));
    }
    let scope = scope.trim();
    if scope.is_empty() {
        return Ok(());
    }
    let linked: Option<String> = sqlx::query_scalar(
        "SELECT coalesce(project_id,'') FROM canvas_projects WHERE user_id=? AND id=?",
    )
    .bind(user)
    .bind(scope)
    .fetch_optional(&mut *db)
    .await?;
    match linked {
        Some(project) if project.trim().is_empty() => Ok(()),
        Some(project) => repo_project_context::active(db, user, project.trim()).await,
        None => repo_project_context::active(db, user, scope).await,
    }
}

pub async fn validate_in(
    db: &mut SqliteConnection,
    user: &str,
    scope: &str,
    sources: &[Value],
) -> Result<Sources, DbError> {
    require_scope_in(db, user, scope).await?;
    if sources.is_empty() {
        return Err(DbError::Invalid("时间线没有可渲染的媒体片段".into()));
    }
    let mut rows = Sources::new();
    for item in sources {
        let id = item["resourceId"]
            .as_str()
            .filter(|s| {
                !s.trim().is_empty()
                    && s.trim() == *s
                    && !s.contains(['/', '\\', ':', '?', '#'])
                    && !s.chars().any(char::is_control)
                    && !matches!(*s, "." | "..")
            })
            .ok_or_else(|| DbError::Invalid("时间线素材标识无效".into()))?;
        if !rows.contains_key(id) {
            let row: ResourceRow = sqlx::query_as(&format!(
                "{RESOURCE_SELECT} WHERE user_id=? AND id=? AND status='ready'"
            ))
            .bind(user)
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| DbError::NotFound("时间线素材不存在或尚未就绪".into()))?;
            if row.size <= 0
                || row.object_key.trim().is_empty()
                || !matches!(row.provider.as_str(), "local" | "s3")
            {
                return Err(DbError::Invalid("时间线素材存储不可用".into()));
            }
            rows.insert(id.to_owned(), row);
        }
        let kind = rows[id].kind.as_str();
        if !matches!(
            (item["kind"].as_str(), kind),
            (Some("video"), "video")
                | (Some("image"), "image")
                | (Some("audio"), "audio" | "video")
        ) {
            return Err(DbError::Invalid("时间线片段与工作区素材类型不匹配".into()));
        }
    }
    Ok(rows)
}

pub fn source_hash(rows: &Sources) -> String {
    let mut digest = Sha256::new();
    for row in rows.values() {
        digest.update(
            json!([
                row.id,
                row.kind,
                row.provider,
                row.endpoint,
                row.bucket,
                row.object_key,
                row.mime_type,
                row.size,
                row.etag
            ])
            .to_string(),
        );
    }
    hex::encode(digest.finalize())
}

pub(crate) async fn prepare_in(
    db: &mut SqliteConnection,
    user: &str,
    scope: &str,
    input: &mut Value,
) -> Result<(), DbError> {
    if input["projectId"].as_str().unwrap_or_default().trim() != scope.trim() {
        return Err(DbError::Invalid("时间线项目与任务不一致".into()));
    }
    let sources = input["renderSources"]
        .as_array()
        .ok_or_else(|| DbError::Invalid("任务缺少时间线素材".into()))?;
    let rows = validate_in(db, user, scope, sources).await?;
    input["renderSourceHash"] = json!(source_hash(&rows));
    Ok(())
}

pub const FILE_NAME: &str = "timeline-render.mp4";

pub fn artifact_key(task_id: &str) -> String {
    hex::encode(Sha256::digest(format!("{}:0", task_id.trim())))
}

pub struct RenderFile {
    pub row: CreateResourceInput,
    pub endpoint: String,
    pub bucket: String,
}

pub struct Completion<'a> {
    pub sources: &'a [Value],
    pub source_hash: &'a str,
    pub subtitle_srt: &'a str,
    pub file: Option<RenderFile>,
    pub previous: Option<&'a ResourceRow>,
}

/// 只有仍被当前执行认领的任务能发布成片。资源登记、来源复核和任务终态在同一写事务中。
pub async fn finish(
    pool: &SqlitePool,
    task: &TaskRow,
    job: Completion<'_>,
) -> Result<bool, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=? AND id=? AND type='timeline_render'
          AND status='running' AND attempts=? AND input_json=? AND coalesce(project_id,'')=?)",
    )
    .bind(&task.user_id)
    .bind(&task.id)
    .bind(task.attempts)
    .bind(&task.input_json)
    .bind(&task.project_id)
    .fetch_one(&mut *tx)
    .await?;
    if !running {
        return Ok(false);
    }
    let rows = validate_in(&mut tx, &task.user_id, &task.project_id, job.sources).await?;
    if source_hash(&rows) != job.source_hash {
        return Err(DbError::Conflict("渲染期间源素材已变化".into()));
    }
    let key = artifact_key(&task.id);
    let artifact = if let Some(mut file) = job.file {
        if let Some(old) = job.previous {
            if old.user_id != task.user_id
                || !matches!(old.status.as_str(), "pending" | "failed")
                || old.kind != "video"
            {
                return Err(DbError::Conflict("旧渲染记录无法重用".into()));
            }
            // 旧 Go 进程可能在媒体记录仍处于 pending 时中断。重编码后文件大小可能不同。
            let changed=sqlx::query("UPDATE resources SET size=? WHERE user_id=? AND id=? AND upload_key=? AND status=?")
                .bind(file.row.size).bind(&task.user_id).bind(&old.id).bind(&key).bind(&old.status)
                .execute(&mut *tx).await?;
            if changed.rows_affected() != 1 {
                return Err(DbError::Conflict("旧渲染记录已变化".into()));
            }
            file.row.id = Some(old.id.clone());
        }
        let receipt = UploadCommit {
            key: &key,
            source: UploadSource::Multipart,
            retry: job.previous,
        };
        create_resource_in(
            &mut tx,
            &task.user_id,
            file.row,
            &file.endpoint,
            &file.bucket,
            Some(receipt),
        )
        .await?
    } else {
        let old = job
            .previous
            .ok_or_else(|| DbError::Invalid("缺少可恢复的渲染结果".into()))?;
        sqlx::query_as::<_,ResourceRow>(&format!("{RESOURCE_SELECT} WHERE user_id=? AND id=? AND upload_key=?
            AND status='ready' AND kind='video' AND object_key=? AND size=? AND coalesce(e_tag,'')=?"))
            .bind(&task.user_id).bind(&old.id).bind(&key).bind(&old.object_key).bind(old.size).bind(&old.etag)
            .fetch_optional(&mut *tx).await?.ok_or_else(||DbError::Conflict("已有渲染结果已变化".into()))?
    };
    let mut result = json!({
        "video":{"resourceId":artifact.id,"mimeType":"video/mp4","fileName":FILE_NAME,"durationMs":artifact.duration_ms},
        "resourceId":artifact.id,"fileName":FILE_NAME,"size":artifact.size,"durationMs":artifact.duration_ms,
    });
    if !job.subtitle_srt.is_empty() {
        result["subtitleSrt"] = json!(job.subtitle_srt);
    }
    let changed=sqlx::query("UPDATE tasks SET status='succeeded',stage='渲染完成',progress=100,error='',error_code='',
        result_json=?1,updated_at=?2,completed_at=?2 WHERE id=?3 AND user_id=?4 AND status='running'")
        .bind(result.to_string()).bind(chrono::Utc::now().to_rfc3339()).bind(&task.id).bind(&task.user_id)
        .execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests;
