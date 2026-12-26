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
    let mut tx = pool.begin().await?;
    let rows_affected = match scope {
        "canvas" => {
            sqlx::query(
                "UPDATE canvas_projects SET library_folder_id = '' \
                 WHERE user_id = ? AND library_folder_id = ?",
            )
            .bind(user_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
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

const MAX_SNAPSHOTS_PER_CANVAS: i64 = 50;

fn count_nodes_and_edges(payload_json: &str) -> (i64, i64) {
    // 轻量统计，避免在 beeftv-db 中强制引入完整文档结构
    let nodes = payload_json.matches("\"id\"").count() as i64;
    let edges = payload_json.matches("\"fromNodeId\"").count() as i64;
    (nodes, edges)
}

pub async fn create_canvas_snapshot(
    pool: &SqlitePool,
    user_id: &str,
    canvas_id: &str,
    revision: i64,
    title: String,
    payload_json: String,
    reason: &str,
) -> Result<CanvasSnapshotRow, DbError> {
    let now = now_rfc3339();
    let (node_count, connection_count) = count_nodes_and_edges(&payload_json);
    let payload_bytes = payload_json.len() as i64;
    let row = CanvasSnapshotRow {
        id: Uuid::new_v4().to_string(),
        canvas_id: canvas_id.to_string(),
        user_id: user_id.to_string(),
        revision,
        title,
        node_count,
        connection_count,
        payload_bytes,
        payload_json,
        reason: if reason.trim().is_empty() {
            "auto".to_string()
        } else {
            reason.trim().to_string()
        },
        content_updated_at: now.clone(),
        created_at: now,
    };

    let mut tx = pool.begin().await?;
    // 对齐 Go UNIQUE(canvas_id, revision)：同版本重新打快照时覆盖记录并保留最新 reason/时间。
    sqlx::query(
        "INSERT INTO canvas_snapshots \
         (id, canvas_id, user_id, revision, title, node_count, connection_count, \
          payload_bytes, payload_json, reason, content_updated_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(canvas_id, revision) DO UPDATE SET \
         title = excluded.title, node_count = excluded.node_count, \
         connection_count = excluded.connection_count, payload_bytes = excluded.payload_bytes, \
         payload_json = excluded.payload_json, reason = excluded.reason, \
         content_updated_at = excluded.content_updated_at, created_at = excluded.created_at",
    )
    .bind(&row.id)
    .bind(&row.canvas_id)
    .bind(&row.user_id)
    .bind(row.revision)
    .bind(&row.title)
    .bind(row.node_count)
    .bind(row.connection_count)
    .bind(row.payload_bytes)
    .bind(&row.payload_json)
    .bind(&row.reason)
    .bind(&row.content_updated_at)
    .bind(&row.created_at)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "DELETE FROM canvas_snapshots \
         WHERE user_id = ? AND canvas_id = ? \
         AND id NOT IN ( \
             SELECT id FROM canvas_snapshots \
             WHERE user_id = ? AND canvas_id = ? \
             ORDER BY revision DESC, created_at DESC LIMIT ? \
         )",
    )
    .bind(user_id)
    .bind(canvas_id)
    .bind(user_id)
    .bind(canvas_id)
    .bind(MAX_SNAPSHOTS_PER_CANVAS)
    .execute(&mut *tx)
    .await?;

    let persisted_id: String = sqlx::query_scalar(
        "SELECT id FROM canvas_snapshots WHERE canvas_id = ? AND revision = ? AND user_id = ?",
    )
    .bind(canvas_id)
    .bind(revision)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut out = row;
    out.id = persisted_id;
    Ok(out)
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

/// 事务化恢复画布快照：先备份当前版本快照，再原子递增 revision 写回画布与恢复后快照。
pub async fn restore_canvas_snapshot(
    pool: &SqlitePool,
    user_id: &str,
    canvas_id: &str,
    snapshot_id: &str,
    expected_revision: i64,
) -> Result<Option<CanvasProjectRow>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let snapshot = sqlx::query_as::<_, CanvasSnapshotRow>(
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
    .fetch_optional(&mut *tx)
    .await?;
    let Some(mut snapshot) = snapshot else {
        return Ok(None);
    };

    let current = sqlx::query_as::<_, CanvasProjectRow>(
        "SELECT id, user_id, COALESCE(project_id, '') AS project_id, \
         COALESCE(library_folder_id, '') AS library_folder_id, \
         COALESCE(title, '') AS title, COALESCE(payload_json, '{}') AS payload_json, \
         COALESCE(revision, 1) AS revision, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_projects WHERE id = ? AND user_id = ?",
    )
    .bind(canvas_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(current) = current else {
        return Ok(None);
    };
    if current.revision != expected_revision {
        return Err(DbError::RevisionConflict { expected: expected_revision, actual: current.revision });
    }

    snapshot.payload_json = crate::repo_project_context::align_payload(
        &mut tx, snapshot.payload_json, &current.project_id,
    ).await?;
    let now = now_rfc3339();
    let (cur_nodes, cur_edges) = count_nodes_and_edges(&current.payload_json);
    sqlx::query(
        "INSERT INTO canvas_snapshots \
         (id, canvas_id, user_id, revision, title, node_count, connection_count, \
          payload_bytes, payload_json, reason, content_updated_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'before_restore', ?, ?) \
         ON CONFLICT(canvas_id, revision) DO UPDATE SET \
         title = excluded.title, payload_json = excluded.payload_json, \
         reason = 'before_restore', created_at = excluded.created_at",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(canvas_id)
    .bind(user_id)
    .bind(current.revision)
    .bind(&current.title)
    .bind(cur_nodes)
    .bind(cur_edges)
    .bind(current.payload_json.len() as i64)
    .bind(&current.payload_json)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    let next_rev = current.revision + 1;
    let res = sqlx::query(
        "UPDATE canvas_projects SET title = ?, payload_json = ?, revision = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND revision = ?",
    )
    .bind(&snapshot.title)
    .bind(&snapshot.payload_json)
    .bind(next_rev)
    .bind(&now)
    .bind(canvas_id)
    .bind(user_id)
    .bind(current.revision)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::RevisionConflict {
            expected: current.revision,
            actual: current.revision + 1,
        });
    }

    let (rest_nodes, rest_edges) = count_nodes_and_edges(&snapshot.payload_json);
    sqlx::query(
        "INSERT INTO canvas_snapshots \
         (id, canvas_id, user_id, revision, title, node_count, connection_count, \
          payload_bytes, payload_json, reason, content_updated_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'restored', ?, ?) \
         ON CONFLICT(canvas_id, revision) DO UPDATE SET \
         title = excluded.title, payload_json = excluded.payload_json, \
         reason = 'restored', created_at = excluded.created_at",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(canvas_id)
    .bind(user_id)
    .bind(next_rev)
    .bind(&snapshot.title)
    .bind(rest_nodes)
    .bind(rest_edges)
    .bind(snapshot.payload_json.len() as i64)
    .bind(&snapshot.payload_json)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    let updated = CanvasProjectRow {
        id: current.id,
        user_id: current.user_id,
        project_id: current.project_id,
        library_folder_id: current.library_folder_id,
        title: snapshot.title,
        payload_json: snapshot.payload_json,
        revision: next_rev,
        created_at: current.created_at,
        updated_at: now,
    };
    tx.commit().await?;
    Ok(Some(updated))
}
