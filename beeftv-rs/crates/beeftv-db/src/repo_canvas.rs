//! Personal canvas writes. Callers with related changes use the same SQLite transaction.
use crate::{
    DbError,
    models::{CanvasProjectRow, CanvasSnapshotRow},
    repo_project_context,
};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

pub(crate) mod delta;
pub mod drawings;
mod page;
mod summary;
#[cfg(test)]
mod tests;
pub use page::{CanvasQuery, page};

pub async fn history(
    pool: &SqlitePool,
    user: &str,
    id: &str,
) -> Result<(i64, Vec<CanvasSnapshotRow>), DbError> {
    let mut tx = pool.begin().await?;
    let current: i64 =
        sqlx::query_scalar("SELECT revision FROM canvas_projects WHERE user_id=? AND id=?")
            .bind(user)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    let rows=sqlx::query_as("SELECT id,canvas_id,user_id,revision,coalesce(title,'') title,
        coalesce(node_count,0) node_count,coalesce(connection_count,0) connection_count,coalesce(payload_bytes,0) payload_bytes,
        '' payload_json,coalesce(reason,'automatic') reason,CAST(coalesce(content_updated_at,created_at) AS TEXT) content_updated_at,
        CAST(created_at AS TEXT) created_at FROM canvas_snapshots
        WHERE user_id=? AND canvas_id=? ORDER BY revision DESC LIMIT 20")
        .bind(user).bind(id).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok((current, rows))
}

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    for statement in [
        "CREATE INDEX IF NOT EXISTS idx_personal_canvas_recent ON canvas_projects(user_id,updated_at DESC,id)",
        "CREATE INDEX IF NOT EXISTS idx_personal_canvas_project ON canvas_projects(user_id,project_id,updated_at DESC,id)",
        "CREATE INDEX IF NOT EXISTS idx_personal_canvas_name ON canvas_projects(user_id,title,id)",
        "CREATE TABLE IF NOT EXISTS canvas_snapshot_resources (
            snapshot_id TEXT NOT NULL, resource_id TEXT NOT NULL,
            PRIMARY KEY(snapshot_id,resource_id), FOREIGN KEY(resource_id) REFERENCES resources(id) ON DELETE RESTRICT)",
        "CREATE INDEX IF NOT EXISTS idx_canvas_snapshot_resource ON canvas_snapshot_resources(resource_id)",
        "CREATE TRIGGER IF NOT EXISTS delete_canvas_snapshot_resources AFTER DELETE ON canvas_snapshots
            BEGIN DELETE FROM canvas_snapshot_resources WHERE snapshot_id=OLD.id; END",
    ] {
        sqlx::query(statement).execute(pool).await?;
    }
    summary::install(pool).await
}

pub(crate) const SELECT:&str="SELECT id,user_id,coalesce(project_id,'') project_id,coalesce(library_folder_id,'') library_folder_id,
        coalesce(title,'') title,coalesce(payload_json,'{}') payload_json,revision,
        CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at FROM canvas_projects";

pub(crate) async fn read_in(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
) -> Result<Option<CanvasProjectRow>, DbError> {
    Ok(
        sqlx::query_as(&format!("{SELECT} WHERE id=? AND user_id=?"))
            .bind(id)
            .bind(user)
            .fetch_optional(db)
            .await?,
    )
}

async fn folder_check(db: &mut SqliteConnection, user: &str, folder: &str) -> Result<(), DbError> {
    if !folder.is_empty() && !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM canvas_library_folders WHERE id=? AND user_id=? AND deleted_at IS NULL)")
       .bind(folder).bind(user).fetch_one(db).await? {
        return Err(DbError::NotFound("画布文件夹不存在".into()))
    }
    Ok(())
}

pub(crate) fn parse_document(payload: &str) -> Result<Value, DbError> {
    let mut doc = serde_json::from_str::<Value>(payload)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| DbError::Invalid("画布文档无效".into()))?;
    for key in ["nodes", "connections"] {
        if doc[key].is_null() {
            doc[key] = json!([])
        }
        if !doc[key].is_array() {
            return Err(DbError::Invalid("画布节点或连线无效".into()));
        }
    }
    Ok(doc)
}

fn normalized(row: &CanvasProjectRow) -> Result<Value, DbError> {
    let mut doc = parse_document(&row.payload_json)?;
    doc["id"] = json!(row.id);
    doc["title"] = json!(row.title);
    doc["folderId"] = json!(row.library_folder_id);
    doc["projectId"] = json!(row.project_id);
    if !row.project_id.is_empty() {
        doc["workspaceProjectId"] = json!(row.project_id);
    }
    doc["revision"] = json!(row.revision);
    doc["createdAt"] = json!(row.created_at);
    doc["updatedAt"] = json!(row.updated_at);
    Ok(doc)
}

pub async fn create_in(
    db: &mut SqliteConnection,
    mut row: CanvasProjectRow,
) -> Result<CanvasProjectRow, DbError> {
    if row.id.trim().is_empty() || row.user_id.trim().is_empty() {
        return Err(DbError::Invalid("画布标识无效".into()));
    }
    if !row.project_id.is_empty() {
        repo_project_context::active(db, &row.user_id, &row.project_id).await?;
        repo_project_context::touch(db, &row.user_id, &row.project_id).await?;
    }
    folder_check(db, &row.user_id, &row.library_folder_id).await?;
    parse_document(&row.payload_json)?;
    row.payload_json =
        repo_project_context::align_payload(db, row.payload_json, &row.project_id).await?;
    crate::repo_user_data::check_size(db, row.payload_json.len()).await?;
    if row.payload_json.len() >= 4096 {
        row.payload_json = delta::encode(&parse_document(&row.payload_json)?)?.0;
    }
    row.revision = 1;
    if row.created_at.is_empty() {
        row.created_at = Utc::now().to_rfc3339()
    }
    row.updated_at = row.created_at.clone();
    let inserted=sqlx::query(
        "INSERT INTO canvas_projects (id,user_id,project_id,library_folder_id,title,payload_json,revision,created_at,updated_at)
        VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
    ).bind(&row.id).bind(&row.user_id).bind(&row.project_id).bind(&row.library_folder_id)
      .bind(&row.title).bind(&row.payload_json).bind(row.revision).bind(&row.created_at).bind(&row.updated_at)
      .execute(db).await?;
    if inserted.rows_affected() != 1 {
        return Err(DbError::Conflict("画布标识已使用".into()));
    }
    Ok(row)
}

pub async fn create(
    pool: &SqlitePool,
    row: CanvasProjectRow,
    initial_snapshot: bool,
) -> Result<CanvasProjectRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = create_in(&mut tx, row).await?;
    if initial_snapshot {
        snapshot_in(&mut tx, &row, &row.title, "create", &row.created_at).await?;
    }
    tx.commit().await?;
    Ok(row)
}

/// Compare the same content as Go, ignoring volatile client state.
fn equivalent(a: &Value, b: &Value) -> bool {
    fn entries(doc: &Value) -> impl Iterator<Item = (&String, &Value)> {
        doc.as_object().unwrap().iter().filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "revision" | "updatedAt" | "createdAt" | "viewport" | "remoteContentHash"
            )
        })
    }
    entries(a).all(|(k, v)| b.get(k) == Some(v)) && entries(a).count() == entries(b).count()
}

async fn snapshot_resources(
    db: &mut SqliteConnection,
    user: &str,
    doc: &Value,
    require_all: bool,
    snapshot: Option<&str>,
) -> Result<(), DbError> {
    let mut ids = std::collections::HashSet::new();
    crate::repo_assets::references(doc, "", &mut ids, false)?;
    let raw = json!(ids).to_string();
    if require_all
        && !ids.is_empty()
        && crate::repo_team_canvas::missing_resource(db, user, &raw).await?
    {
        return Err(DbError::Conflict(
            "画布引用的资源不存在或尚未就绪，无法恢复".into(),
        ));
    }
    if let Some(id) = snapshot {
        sqlx::query("DELETE FROM canvas_snapshot_resources WHERE snapshot_id=?")
            .bind(id)
            .execute(&mut *db)
            .await?;
        if !ids.is_empty() {
            sqlx::query(
                "INSERT INTO canvas_snapshot_resources(snapshot_id,resource_id)
                SELECT ?,r.id FROM json_each(?) ref JOIN resources r ON r.id=ref.value
                WHERE r.user_id=? AND r.status='ready'",
            )
            .bind(id)
            .bind(raw)
            .bind(user)
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

pub(crate) async fn snapshot_in(
    db: &mut SqliteConnection,
    before: &CanvasProjectRow,
    title: &str,
    reason: &str,
    now: &str,
) -> Result<CanvasSnapshotRow, DbError> {
    let doc = normalized(before)?;
    let payload = doc.to_string();
    let row=sqlx::query_as::<_,CanvasSnapshotRow>(
        "INSERT INTO canvas_snapshots (id,canvas_id,user_id,revision,title,node_count,connection_count,payload_bytes,
            payload_json,reason,content_updated_at,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(canvas_id,revision) DO UPDATE SET title=excluded.title,node_count=excluded.node_count,
           connection_count=excluded.connection_count,payload_bytes=excluded.payload_bytes,
           payload_json=excluded.payload_json,reason=excluded.reason,content_updated_at=excluded.content_updated_at,
           created_at=excluded.created_at WHERE user_id=excluded.user_id
         RETURNING id,canvas_id,user_id,revision,title,node_count,connection_count,payload_bytes,payload_json,reason,
           CAST(content_updated_at AS TEXT) content_updated_at,CAST(created_at AS TEXT) created_at",
    ).bind(Uuid::new_v4().to_string()).bind(&before.id).bind(&before.user_id).bind(before.revision)
     .bind(title).bind(doc["nodes"].as_array().unwrap().len() as i64)
     .bind(doc["connections"].as_array().unwrap().len() as i64)
     .bind(payload.len() as i64).bind(payload).bind(reason).bind(&before.updated_at).bind(now)
     .fetch_one(&mut *db).await?;
    snapshot_resources(
        db,
        &before.user_id,
        &doc,
        reason == "before_restore",
        Some(&row.id),
    )
    .await?;
    sqlx::query(
        "DELETE FROM canvas_snapshots WHERE id IN (
             SELECT id FROM (
                SELECT id, row_number() OVER newer AS position, SUM(payload_bytes) OVER newer AS total
                FROM canvas_snapshots WHERE user_id=? AND canvas_id=?
                WINDOW newer AS (ORDER BY revision DESC)
             ) WHERE position>20 OR (position>1 AND total>134217728)
         )",
    )
    .bind(&before.user_id)
    .bind(&before.id)
    .execute(db)
    .await?;
    Ok(row)
}

/// Must run in a transaction. Revision guards and history failures both abort the outer write.
pub async fn save_in(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
    title: Option<String>,
    payload_json: Option<String>,
    expected_revision: Option<i64>,
    reason: &str,
) -> Result<Option<CanvasProjectRow>, DbError> {
    let Some(before) = read_in(db, user, id).await? else {
        return Ok(None);
    };
    if let Some(expected) = expected_revision
        && expected != before.revision
    {
        return Err(DbError::RevisionConflict {
            expected,
            actual: before.revision,
        });
    }
    let restore = reason == "before_restore";
    let payload = if let Some(payload) = payload_json {
        let doc = parse_document(&payload)?;
        if restore {
            snapshot_resources(db, user, &doc, true, None).await?;
        }
        let aligned = repo_project_context::align_payload(db, payload, &before.project_id).await?;
        let len = aligned.len();
        let encoded = if doc["nodes"]
            .as_array()
            .is_some_and(|items| items.len() >= 64)
        {
            delta::encode(&parse_document(&aligned)?)?.0
        } else {
            aligned
        };
        Prepared { doc, encoded, len }
    } else {
        Prepared {
            doc: Value::Null,
            encoded: before.payload_json.clone(),
            len: 0,
        }
    };
    save_prepared(db, before, title, payload, reason)
        .await
        .map(Some)
}

pub(crate) struct Prepared {
    pub doc: Value,
    pub encoded: String,
    pub len: usize,
}

// 画布操作已持有解析后的文档，直接编码并沿用同一条版本、配额和历史保存路径。
pub(crate) fn prepare_document(mut doc: Value, before: &CanvasProjectRow) -> Result<Prepared, DbError> {
    if !doc["nodes"].is_array() || !doc["connections"].is_array() {
        return Err(DbError::Invalid("画布节点或连线无效".into()));
    }
    if before.project_id.is_empty() {
        doc.as_object_mut().unwrap().remove("projectId");
    } else {
        doc["projectId"] = json!(before.project_id);
        doc.as_object_mut().unwrap().remove("workspaceProjectId");
    }
    let (encoded, len) = delta::encode(&doc)?;
    Ok(Prepared { doc, encoded, len })
}

pub(crate) async fn save_prepared(
    db: &mut SqliteConnection,
    before: CanvasProjectRow,
    title: Option<String>,
    prepared: Prepared,
    reason: &str,
) -> Result<CanvasProjectRow, DbError> {
    let user = &before.user_id;
    let id = &before.id;
    let Prepared {
        doc,
        encoded: payload,
        len,
    } = prepared;
    crate::repo_user_data::check_size(db, len).await?;
    let restore = reason == "before_restore";
    let mut folder = before.library_folder_id.clone();
    if matches!(reason, "save" | "commit" | "before_restore")
        && let Some(field) = doc.get("folderId")
    {
        folder = match field {
            Value::Null => String::new(),
            Value::String(s) => s.trim().to_owned(),
            _ => return Err(DbError::Invalid("画布文件夹标识无效".into())),
        };
        if folder != before.library_folder_id {
            folder_check(db, user, &folder).await?
        }
    }
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, false);
    let after = CanvasProjectRow {
        id: before.id.clone(),
        user_id: before.user_id.clone(),
        project_id: before.project_id.clone(),
        library_folder_id: folder,
        title: title.unwrap_or_else(|| before.title.clone()),
        payload_json: payload,
        revision: before.revision + 1,
        created_at: before.created_at.clone(),
        updated_at: now.clone(),
    };
    let should_capture = !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM canvas_snapshots WHERE user_id=? AND canvas_id=?
           AND (revision=? OR (NOT ? AND datetime(created_at)>datetime(?, '-5 minutes'))))",
    )
    .bind(user)
    .bind(id)
    .bind(before.revision)
    .bind(restore)
    .bind(&now)
    .fetch_one(&mut *db)
    .await?;
    if should_capture && (restore || !equivalent(&normalized(&before)?, &normalized(&after)?)) {
        snapshot_in(
            db,
            &before,
            &before.title,
            if restore {
                "before_restore"
            } else {
                "automatic"
            },
            &now,
        )
        .await?;
    }
    let result=sqlx::query(
        "UPDATE canvas_projects SET title=?,payload_json=?,library_folder_id=?,revision=revision+1,updated_at=?
         WHERE id=? AND user_id=? AND revision=?"
    ).bind(&after.title).bind(&after.payload_json).bind(&after.library_folder_id).bind(now)
     .bind(id).bind(user).bind(before.revision).execute(db).await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("画布版本已变化".into()));
    }
    Ok(after)
}

pub async fn save(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    title: Option<String>,
    payload_json: Option<String>,
    expected_revision: Option<i64>,
    reason: &str,
) -> Result<Option<CanvasProjectRow>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = save_in(
        &mut tx,
        user,
        id,
        title,
        payload_json,
        expected_revision,
        reason,
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}
