//! 原版前端高频兼容表仓储（1:1 对齐 Go 物理表）：
//! - 文件夹三张表：`canvas_library_folders` / `asset_folders` / `project_folders`
//! - 画布历史快照：`canvas_snapshots`（列名 `canvas_id`）与事务化恢复

use crate::models::{CanvasProjectRow, CanvasSnapshotRow, LibraryFolderRow};
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

// ---------- Library Folders (canvas_library_folders / asset_folders / project_folders) ----------

pub async fn list_library_folders(
    pool: &SqlitePool,
    user_id: &str,
    scope: &str,
) -> Result<Vec<LibraryFolderRow>, DbError> {
    let rows = match scope {
        "canvas" => {
            sqlx::query_as::<_, LibraryFolderRow>(
                "SELECT id, user_id, 'canvas' AS scope, '' AS parent_id, \
                 COALESCE(name, '') AS name, 0 AS sort_order, \
                 COALESCE(cover_resource_id, '') AS cover_resource_id, \
                 CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
                 FROM canvas_library_folders \
                 WHERE user_id = ? AND deleted_at IS NULL \
                 ORDER BY created_at ASC",
            )
            .bind(user_id)
            .fetch_all(pool)
            .await?
        }
        "asset" => {
            sqlx::query_as::<_, LibraryFolderRow>(
                "SELECT id, user_id, 'asset' AS scope, '' AS parent_id, \
                 COALESCE(name, '') AS name, COALESCE(position, 0) AS sort_order, \
                 '' AS cover_resource_id, \
                 CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
                 FROM asset_folders \
                 WHERE user_id = ? \
                 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id)
            .fetch_all(pool)
            .await?
        }
        _ => {
            sqlx::query_as::<_, LibraryFolderRow>(
                "SELECT id, user_id, 'project' AS scope, \
                 COALESCE(parent_id, '') AS parent_id, \
                 COALESCE(name, '') AS name, 0 AS sort_order, \
                 '' AS cover_resource_id, \
                 CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
                 FROM project_folders \
                 WHERE user_id = ? \
                 ORDER BY created_at ASC",
            )
            .bind(user_id)
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

pub async fn get_library_folder(
    pool: &SqlitePool,
    user_id: &str,
    scope: &str,
    id: &str,
) -> Result<Option<LibraryFolderRow>, DbError> {
    let row = match scope {
        "canvas" => {
            sqlx::query_as::<_, LibraryFolderRow>(
                "SELECT id, user_id, 'canvas' AS scope, '' AS parent_id, \
                 COALESCE(name, '') AS name, 0 AS sort_order, \
                 COALESCE(cover_resource_id, '') AS cover_resource_id, \
                 CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
                 FROM canvas_library_folders \
                 WHERE id = ? AND user_id = ? AND deleted_at IS NULL",
            )
            .bind(id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?
        }
        "asset" => {
            sqlx::query_as::<_, LibraryFolderRow>(
                "SELECT id, user_id, 'asset' AS scope, '' AS parent_id, \
                 COALESCE(name, '') AS name, COALESCE(position, 0) AS sort_order, \
                 '' AS cover_resource_id, \
                 CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
                 FROM asset_folders \
                 WHERE id = ? AND user_id = ?",
            )
            .bind(id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?
        }
        _ => {
            sqlx::query_as::<_, LibraryFolderRow>(
                "SELECT id, user_id, 'project' AS scope, \
                 COALESCE(parent_id, '') AS parent_id, \
                 COALESCE(name, '') AS name, 0 AS sort_order, \
                 '' AS cover_resource_id, \
                 CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
                 FROM project_folders \
                 WHERE id = ? AND user_id = ?",
            )
            .bind(id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?
        }
    };
    Ok(row)
}

pub async fn create_library_folder(
    pool: &SqlitePool,
    user_id: &str,
    scope: &str,
    name: String,
    parent_id: String,
    sort_order: i64,
) -> Result<LibraryFolderRow, DbError> {
    let now = now_rfc3339();
    let id = Uuid::new_v4().to_string();
    match scope {
        "canvas" => {
            sqlx::query(
                "INSERT INTO canvas_library_folders \
                 (id, user_id, name, cover_resource_id, created_at, updated_at) \
                 VALUES (?, ?, ?, '', ?, ?)",
            )
            .bind(&id)
            .bind(user_id)
            .bind(&name)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
        "asset" => {
            let name_key = name.trim().to_ascii_lowercase();
            sqlx::query(
                "INSERT INTO asset_folders \
                 (id, user_id, name, name_key, position, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(user_id)
            .bind(&name)
            .bind(&name_key)
            .bind(sort_order)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
        _ => {
            sqlx::query(
                "INSERT INTO project_folders \
                 (id, user_id, parent_id, name, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(user_id)
            .bind(&parent_id)
            .bind(&name)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
    }

    Ok(LibraryFolderRow {
        id,
        user_id: user_id.to_string(),
        scope: scope.to_string(),
        parent_id: if scope == "project" {
            parent_id
        } else {
            String::new()
        },
        name,
        sort_order: if scope == "asset" { sort_order } else { 0 },
        cover_resource_id: String::new(),
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn update_library_folder(
    pool: &SqlitePool,
    user_id: &str,
    scope: &str,
    id: &str,
    name: Option<String>,
    parent_id: Option<String>,
    sort_order: Option<i64>,
) -> Result<Option<LibraryFolderRow>, DbError> {
    let Some(mut current) = get_library_folder(pool, user_id, scope, id).await? else {
        return Ok(None);
    };
    if let Some(n) = name {
        current.name = n;
    }
    if let Some(p) = parent_id {
        current.parent_id = p;
    }
    if let Some(s) = sort_order {
        current.sort_order = s;
    }
    current.updated_at = now_rfc3339();

    match scope {
        "canvas" => {
            sqlx::query(
                "UPDATE canvas_library_folders SET name = ?, updated_at = ? \
                 WHERE id = ? AND user_id = ? AND deleted_at IS NULL",
            )
            .bind(&current.name)
            .bind(&current.updated_at)
            .bind(id)
            .bind(user_id)
            .execute(pool)
            .await?;
        }
        "asset" => {
            let name_key = current.name.trim().to_ascii_lowercase();
            sqlx::query(
                "UPDATE asset_folders SET name = ?, name_key = ?, position = ?, updated_at = ? \
                 WHERE id = ? AND user_id = ?",
            )
            .bind(&current.name)
            .bind(&name_key)
            .bind(current.sort_order)
            .bind(&current.updated_at)
            .bind(id)
            .bind(user_id)
            .execute(pool)
            .await?;
        }
        _ => {
            sqlx::query(
                "UPDATE project_folders SET name = ?, parent_id = ?, updated_at = ? \
                 WHERE id = ? AND user_id = ?",
            )
            .bind(&current.name)
            .bind(&current.parent_id)
            .bind(&current.updated_at)
            .bind(id)
            .bind(user_id)
            .execute(pool)
            .await?;
        }
    }

    Ok(Some(current))
}

pub async fn delete_library_folder(
    pool: &SqlitePool,
    user_id: &str,
    scope: &str,
    id: &str,
) -> Result<bool, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let rows_affected = match scope {
        "canvas" => {
            let deleted: Option<bool> = sqlx::query_scalar(
                "SELECT deleted_at IS NOT NULL FROM canvas_library_folders WHERE id=? AND user_id=?",
            )
            .bind(id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
            if deleted != Some(false) {
                return Ok(deleted.is_some());
            }
            let ids = sqlx::query_scalar::<_, String>(
                "SELECT id FROM canvas_projects WHERE user_id=? AND library_folder_id=? ORDER BY id",
            )
            .bind(user_id)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
            for canvas in ids {
                let payload:String=sqlx::query_scalar(
                    "SELECT json_set(payload_json,'$.folderId','') FROM canvas_projects WHERE id=? AND user_id=?"
                ).bind(&canvas).bind(user_id).fetch_one(&mut *tx).await?;
                crate::repo_canvas::save_in(
                    &mut tx,
                    user_id,
                    &canvas,
                    None,
                    Some(payload),
                    None,
                    "save",
                )
                .await?;
            }
            let now = now_rfc3339();
            sqlx::query(
                "UPDATE canvas_library_folders SET deleted_at = ?, updated_at = ? \
                 WHERE id = ? AND user_id = ? AND deleted_at IS NULL",
            )
            .bind(&now)
            .bind(&now)
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
        }
        "asset" => {
            sqlx::query("UPDATE assets SET folder_id = '' WHERE user_id = ? AND folder_id = ?")
                .bind(user_id)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_folders WHERE id = ? AND user_id = ?")
                .bind(id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
        }
        _ => {
            sqlx::query("UPDATE projects SET folder_id = '' WHERE user_id = ? AND folder_id = ?")
                .bind(user_id)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM project_folders WHERE id = ? AND user_id = ?")
                .bind(id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
        }
    };
    tx.commit().await?;
    Ok(rows_affected > 0)
}

// ---------- Canvas Snapshots & Restore (Go `canvas_snapshots.canvas_id`) ----------

pub async fn create_canvas_snapshot(
    pool: &SqlitePool,
    user_id: &str,
    canvas_id: &str,
    revision: i64,
    title: String,
    payload_json: String,
    reason: &str,
) -> Result<CanvasSnapshotRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = crate::repo_canvas::read_in(&mut tx, user_id, canvas_id)
        .await?
        .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    if row.revision != revision {
        return Err(DbError::RevisionConflict {
            expected: revision,
            actual: row.revision,
        });
    }
    if row.payload_json != payload_json {
        return Err(DbError::Conflict("画布内容已变更".into()));
    }
    let snap =
        crate::repo_canvas::snapshot_in(&mut tx, &row, &title, reason.trim(), &now_rfc3339()).await?;
    tx.commit().await?;
    Ok(snap)
}

pub async fn list_canvas_snapshots(
    pool: &SqlitePool,
    user_id: &str,
    canvas_id: &str,
    limit: i64,
) -> Result<Vec<CanvasSnapshotRow>, DbError> {
    let limit = limit.clamp(1, 200);
    let rows = sqlx::query_as::<_, CanvasSnapshotRow>(
        "SELECT id, canvas_id, user_id, COALESCE(revision, 1) AS revision, \
         COALESCE(title, '') AS title, COALESCE(node_count, 0) AS node_count, \
         COALESCE(connection_count, 0) AS connection_count, \
         COALESCE(payload_bytes, 0) AS payload_bytes, \
         COALESCE(payload_json, '{}') AS payload_json, \
         COALESCE(reason, 'auto') AS reason, \
         CAST(COALESCE(content_updated_at, created_at) AS TEXT) AS content_updated_at, \
         CAST(created_at AS TEXT) AS created_at \
         FROM canvas_snapshots \
         WHERE user_id = ? AND canvas_id = ? \
         ORDER BY revision DESC, created_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(canvas_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_canvas_snapshot(
    pool: &SqlitePool,
    user_id: &str,
    canvas_id: &str,
    snapshot_id: &str,
) -> Result<Option<CanvasSnapshotRow>, DbError> {
    let row = sqlx::query_as::<_, CanvasSnapshotRow>(
        "SELECT id, canvas_id, user_id, COALESCE(revision, 1) AS revision, \
         COALESCE(title, '') AS title, COALESCE(node_count, 0) AS node_count, \
         COALESCE(connection_count, 0) AS connection_count, \
         COALESCE(payload_bytes, 0) AS payload_bytes, \
         COALESCE(payload_json, '{}') AS payload_json, \
         COALESCE(reason, 'auto') AS reason, \
         CAST(COALESCE(content_updated_at, created_at) AS TEXT) AS content_updated_at, \
         CAST(created_at AS TEXT) AS created_at \
         FROM canvas_snapshots \
         WHERE id = ? AND user_id = ? AND canvas_id = ?",
    )
    .bind(snapshot_id)
    .bind(user_id)
    .bind(canvas_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn restore_canvas_snapshot(
    pool: &SqlitePool,
    user_id: &str,
    canvas_id: &str,
    snapshot_id: &str,
    expected_revision: i64,
) -> Result<Option<CanvasProjectRow>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let snapshot: Option<(String,String)> = sqlx::query_as(
        "SELECT title,payload_json FROM canvas_snapshots WHERE id=? AND user_id=? AND canvas_id=?",
    )
    .bind(snapshot_id)
    .bind(user_id)
    .bind(canvas_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((title, payload)) = snapshot else {
        return Ok(None);
    };
    let updated = crate::repo_canvas::save_in(
        &mut tx,
        user_id,
        canvas_id,
        Some(title),
        Some(payload),
        Some(expected_revision),
        "before_restore",
    )
    .await?;
    tx.commit().await?;
    Ok(updated)
}
