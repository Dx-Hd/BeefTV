use super::{Operation, ensure_owned_references, lookup, record};
use crate::{
    DbError,
    models::CanvasProjectRow,
    repo_canvas::{self, Prepared},
    repo_team_canvas,
};
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};

pub struct CanvasMember {
    pub workspace: String,
    pub secret_hash: String,
}

async fn authorize(
    db: &mut SqliteConnection,
    op: &Operation,
    member: Option<&CanvasMember>,
) -> Result<(), DbError> {
    if let Some(m) = member {
        let current = crate::repo_member_sessions::resolve_member_session_in(
            db,
            &m.workspace,
            &m.secret_hash,
        )
        .await?;
        if !current.is_some_and(|c| {
            c.id == op.client
                && c.team_id == op.user
                && matches!(c.role.as_str(), "member" | "editor" | "owner" | "admin")
        }) {
            return Err(DbError::Forbidden("当前团队会话不能编辑此画布".into()));
        }
    }
    Ok(())
}

fn prepare(before: &CanvasProjectRow, patch: Value, team: bool) -> Result<Prepared, DbError> {
    let mut doc = repo_canvas::parse_document(&before.payload_json)?;
    if !team {
        doc["title"] = json!(before.title);
        doc["folderId"] = json!(before.library_folder_id);
    }
    repo_canvas::delta::apply(&mut doc, patch, team)?;
    if !team {
        return repo_canvas::prepare_document(doc, before);
    }
    let (encoded, len) = repo_canvas::delta::encode(&doc)?;
    Ok(Prepared { doc, encoded, len })
}

type Reply = (Value, Option<CanvasProjectRow>);

/// Decode/edit/encode before taking the writer slot. The same transaction then
/// checks permission, receipt, revision, resources and the original history.
pub async fn patch_canvas(
    pool: &SqlitePool,
    op: &Operation,
    canvas: &str,
    expected: i64,
    delta: Value,
    member: Option<&CanvasMember>,
) -> Result<Reply, DbError> {
    if op.id.is_empty()
        || op.user.is_empty()
        || op.actor != "manual"
        || expected < 1
        || canvas.is_empty()
    {
        return Err(DbError::Invalid("画布操作或版本无效".into()));
    }
    let before = {
        let mut db = pool.acquire().await?;
        authorize(&mut db, op, member).await?;
        if let Some(prior) = lookup(&mut db, op).await? {
            return Ok((prior, None));
        }
        let before = repo_canvas::read_in(&mut db, &op.user, canvas)
            .await?
            .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
        if before.revision != expected {
            if let Some(prior) = lookup(&mut db, op).await? {
                return Ok((prior, None));
            }
            return Err(DbError::RevisionConflict {
                expected,
                actual: before.revision,
            });
        }
        before
    };
    let team = member.is_some();
    let (before, mut next, delta) = tokio::task::spawn_blocking(move || {
        let prepared = prepare(&before, delta.clone(), team)?;
        Ok::<_, DbError>((before, prepared, delta))
    })
    .await
    .map_err(|_| DbError::Conflict("无法处理画布增量".into()))??;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    authorize(&mut tx, op, member).await?;
    if let Some(prior) = lookup(&mut tx, op).await? {
        return Ok((prior, None));
    }
    let actual: i64 =
        sqlx::query_scalar("SELECT revision FROM canvas_projects WHERE id=? AND user_id=?")
            .bind(canvas)
            .bind(&op.user)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    if actual != expected {
        return Err(DbError::RevisionConflict { expected, actual });
    }
    // Every new or replaced reference is carried in full in the delta.
    // Old, untouched, local-only drafts never grant access to another owner.
    let saved = if team {
        crate::repo_team_projects::drawings::check_resources(&mut tx, &op.user, &next.doc)
            .await
            .map_err(|e| match e {
                crate::repo_team_projects::ProjectError::Sql(e) => DbError::Sqlx(e),
                _ => DbError::Conflict("画布引用的团队素材不存在或尚未保存".into()),
            })?;
        let mut row = before;
        if let Some(title) = next.doc.as_object_mut().unwrap().remove("title") {
            row.title = title
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| DbError::Invalid("画布标题不能为空".into()))?
                .to_owned();
            (next.encoded, next.len) = repo_canvas::delta::encode(&next.doc)?;
        }
        crate::repo_user_data::check_size(&mut tx, next.len).await?;
        row.payload_json = next.encoded;
        repo_team_canvas::save_canvas_tx(&mut tx, row, None, false).await?
    } else {
        ensure_owned_references(&mut tx, &op.user, &Value::Null, &delta).await?;
        let title = next.doc["title"].as_str().map(str::to_owned);
        repo_canvas::save_prepared(&mut tx, before, title, next, "commit").await?
    };
    let result = json!({"canvasId":saved.id,"revision":saved.revision,"title":saved.title,"updatedAt":saved.updated_at});
    record(&mut tx, op, Some(&result)).await?;
    tx.commit().await?;
    Ok((op.response(result, false), Some(saved)))
}
