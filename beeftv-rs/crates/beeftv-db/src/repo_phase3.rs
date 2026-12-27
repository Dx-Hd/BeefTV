//! Phase 3 业务域持久化仓储（1:1 对齐 Go 物理表）：
//! - `canvas_workflows` / `canvas_workflow_revisions` / `canvas_workflow_runs`
//! - `skills`（`owner_id` / `name` / `instruction` / `version_label`）
//! - `art_critiques`

use crate::models::{
    ArtCritiqueRow, CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow, SkillRow,
};
use crate::DbError;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

pub mod workflow_runs;
pub mod workflow_recipes;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

// ---------- Canvas Workflows ----------

pub async fn list_workflows(
    pool: &SqlitePool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<CanvasWorkflowRow>, DbError> {
    let limit = limit.clamp(1, 500);
    let rows = sqlx::query_as::<_, CanvasWorkflowRow>(
        "SELECT id, user_id, COALESCE(revision, 1) AS revision, \
         COALESCE(name, '') AS name, COALESCE(description, '') AS description, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(recipe_cipher, '') AS recipe_cipher, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflows WHERE user_id = ? ORDER BY updated_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_workflow(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<CanvasWorkflowRow>, DbError> {
    let row = sqlx::query_as::<_, CanvasWorkflowRow>(
        "SELECT id, user_id, COALESCE(revision, 1) AS revision, \
         COALESCE(name, '') AS name, COALESCE(description, '') AS description, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(recipe_cipher, '') AS recipe_cipher, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflows WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn create_workflow(
    pool: &SqlitePool,
    user_id: &str,
    name: String,
    description: String,
) -> Result<CanvasWorkflowRow, DbError> {
    let now = now_rfc3339();
    let row = CanvasWorkflowRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        revision: 0,
        name,
        description,
        definition_json: "{}".to_string(),
        recipe_cipher: String::new(),
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO canvas_workflows \
         (id, user_id, revision, name, description, definition_json, recipe_cipher, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(row.revision)
    .bind(&row.name)
    .bind(&row.description)
    .bind(&row.definition_json)
    .bind(&row.recipe_cipher)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

/// 在单一 SQLite 事务中原子发布不可变工作流版本（`canvas_workflow_revisions`）。
pub async fn publish_workflow_version(
    pool: &SqlitePool,
    user_id: &str,
    workflow_id: &str,
    definition_json: String,
    description_override: Option<String>,
) -> Result<Option<CanvasWorkflowRevisionRow>, DbError> {
    let mut tx = pool.begin().await?;
    let wf = sqlx::query_as::<_, CanvasWorkflowRow>(
        "SELECT id, user_id, COALESCE(revision, 0) AS revision, \
         COALESCE(name, '') AS name, COALESCE(description, '') AS description, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(recipe_cipher, '') AS recipe_cipher, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflows WHERE id = ? AND user_id = ?",
    )
    .bind(workflow_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(wf) = wf else {
        return Ok(None);
    };

    let next_ver = wf.revision + 1;
    let def_json = if definition_json.trim().is_empty() {
        "{}".to_string()
    } else {
        definition_json
    };
    let desc = description_override.unwrap_or_else(|| wf.description.clone());
    let rev = CanvasWorkflowRevisionRow {
        template_id: workflow_id.to_string(),
        revision: next_ver,
        user_id: user_id.to_string(),
        name: wf.name,
        description: desc,
        definition_json: def_json,
        recipe_cipher: wf.recipe_cipher,
    };

    sqlx::query(
        "INSERT INTO canvas_workflow_revisions \
         (template_id, revision, user_id, name, description, definition_json, recipe_cipher) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&rev.template_id)
    .bind(rev.revision)
    .bind(&rev.user_id)
    .bind(&rev.name)
    .bind(&rev.description)
    .bind(&rev.definition_json)
    .bind(&rev.recipe_cipher)
    .execute(&mut *tx)
    .await?;

    let now = now_rfc3339();
    sqlx::query(
        "UPDATE canvas_workflows SET revision = ?, definition_json = ?, description = ?, updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(next_ver)
    .bind(&rev.definition_json)
    .bind(&rev.description)
    .bind(&now)
    .bind(workflow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(rev))
}

pub async fn list_workflow_versions(
    pool: &SqlitePool,
    user_id: &str,
    workflow_id: &str,
) -> Result<Vec<CanvasWorkflowRevisionRow>, DbError> {
    let rows = sqlx::query_as::<_, CanvasWorkflowRevisionRow>(
        "SELECT template_id, revision, user_id, COALESCE(name, '') AS name, \
         COALESCE(description, '') AS description, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(recipe_cipher, '') AS recipe_cipher \
         FROM canvas_workflow_revisions \
         WHERE user_id = ? AND template_id = ? ORDER BY revision DESC",
    )
    .bind(user_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_workflow_run(
    pool: &SqlitePool,
    user_id: &str,
    template_id: &str,
    template_revision: i64,
    template_name: String,
    definition_json: String,
    state_json: String,
) -> Result<CanvasWorkflowRunRow, DbError> {
    let now = now_rfc3339();
    let row = CanvasWorkflowRunRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        client_operation_id: Some(Uuid::new_v4().to_string()),
        template_id: template_id.to_string(),
        template_revision,
        template_name,
        definition_json: if definition_json.trim().is_empty() {
            "{}".to_string()
        } else {
            definition_json
        },
        state_json: if state_json.trim().is_empty() {
            "{}".to_string()
        } else {
            state_json
        },
        status: "running".to_string(),
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO canvas_workflow_runs \
         (id, user_id, client_operation_id, request_hash, template_id, template_revision, \
          template_name, definition_json, recipe_cipher, state_json, status, created_at, updated_at) \
         VALUES (?, ?, ?, '', ?, ?, ?, ?, '', ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.client_operation_id)
    .bind(&row.template_id)
    .bind(row.template_revision)
    .bind(&row.template_name)
    .bind(&row.definition_json)
    .bind(&row.state_json)
    .bind(&row.status)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn finish_workflow_run(
    pool: &SqlitePool,
    id: &str,
    status: &str,
    state_json: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let allowed = crate::migration::NATIVE_WORKFLOW;
    let res = sqlx::query(&format!(
        "UPDATE canvas_workflow_runs SET status = ?, state_json = ?, updated_at = ? WHERE id = ? AND {allowed}",
    ))
    .bind(status)
    .bind(state_json)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_workflow_runs(
    pool: &SqlitePool,
    user_id: &str,
    workflow_id: &str,
) -> Result<Vec<CanvasWorkflowRunRow>, DbError> {
    let rows = sqlx::query_as::<_, CanvasWorkflowRunRow>(
        "SELECT id, user_id, client_operation_id, template_id, \
         COALESCE(template_revision, 1) AS template_revision, \
         COALESCE(template_name, '') AS template_name, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(state_json, '{}') AS state_json, \
         COALESCE(status, '') AS status, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflow_runs \
         WHERE user_id = ? AND template_id = ? ORDER BY created_at DESC LIMIT 100",
    )
    .bind(user_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_workflow_with_definition(
    pool: &SqlitePool,
    user_id: &str,
    name: String,
    description: String,
    snapshot: impl Into<workflow_recipes::Snapshot>,
) -> Result<CanvasWorkflowRow, DbError> {
    let workflow_recipes::Snapshot {
        definition: definition_json,
        cipher,
        references,
    } = snapshot.into();
    let now = now_rfc3339();
    let row = CanvasWorkflowRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        revision: 1,
        name,
        description,
        definition_json,
        recipe_cipher: cipher,
        created_at: now.clone(),
        updated_at: now,
    };
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO canvas_workflows \
         (id, user_id, revision, name, description, definition_json, recipe_cipher, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(row.revision)
    .bind(&row.name)
    .bind(&row.description)
    .bind(&row.definition_json)
    .bind(&row.recipe_cipher)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO canvas_workflow_revisions \
         (template_id, revision, user_id, name, description, definition_json, recipe_cipher) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(row.revision)
    .bind(&row.user_id)
    .bind(&row.name)
    .bind(&row.description)
    .bind(&row.definition_json)
    .bind(&row.recipe_cipher)
    .execute(&mut *tx)
    .await?;

    workflow_recipes::protect(&mut tx, user_id, &row.id, &references).await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn get_workflow_revision(
    pool: &SqlitePool,
    user_id: &str,
    workflow_id: &str,
    revision: i64,
) -> Result<Option<CanvasWorkflowRevisionRow>, DbError> {
    let row = sqlx::query_as::<_, CanvasWorkflowRevisionRow>(
        "SELECT template_id, revision, user_id, COALESCE(name, '') AS name, \
         COALESCE(description, '') AS description, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(recipe_cipher, '') AS recipe_cipher \
         FROM canvas_workflow_revisions \
         WHERE user_id = ? AND template_id = ? AND revision = ?",
    )
    .bind(user_id)
    .bind(workflow_id)
    .bind(revision)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// 在单一事务中按 `expected_revision` 原子更新工作流并追加新版本快照。
pub async fn update_workflow_with_revision(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    name: String,
    description: String,
    snapshot: impl Into<workflow_recipes::Snapshot>,
    expected_revision: i64,
) -> Result<Option<CanvasWorkflowRow>, DbError> {
    let mut tx = pool.begin().await?;
    let workflow_recipes::Snapshot {
        definition: definition_json,
        cipher,
        references,
    } = snapshot.into();
    let existing = sqlx::query_as::<_, CanvasWorkflowRow>(
        "SELECT id, user_id, COALESCE(revision, 1) AS revision, \
         COALESCE(name, '') AS name, COALESCE(description, '') AS description, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(recipe_cipher, '') AS recipe_cipher, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflows WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(old) = existing else {
        return Ok(None);
    };
    let actual_rev = old.revision.max(1);
    if expected_revision != actual_rev {
        return Err(DbError::RevisionConflict {
            expected: expected_revision,
            actual: actual_rev,
        });
    }

    // 保底补写旧版本快照（兼容历史未落 revision 表的工作流）。
    sqlx::query(
        "INSERT OR IGNORE INTO canvas_workflow_revisions \
         (template_id, revision, user_id, name, description, definition_json, recipe_cipher) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&old.id)
    .bind(actual_rev)
    .bind(&old.user_id)
    .bind(&old.name)
    .bind(&old.description)
    .bind(&old.definition_json)
    .bind(&old.recipe_cipher)
    .execute(&mut *tx)
    .await?;

    let next_rev = actual_rev + 1;
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE canvas_workflows \
         SET revision = ?, name = ?, description = ?, definition_json = ?, recipe_cipher = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND COALESCE(revision, 1) = ?",
    )
    .bind(next_rev)
    .bind(&name)
    .bind(&description)
    .bind(&definition_json)
    .bind(&cipher)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .bind(old.revision)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() != 1 {
        return Err(DbError::RevisionConflict {
            expected: expected_revision,
            actual: actual_rev,
        });
    }

    sqlx::query(
        "INSERT INTO canvas_workflow_revisions \
         (template_id, revision, user_id, name, description, definition_json, recipe_cipher) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&old.id)
    .bind(next_rev)
    .bind(&old.user_id)
    .bind(&name)
    .bind(&description)
    .bind(&definition_json)
    .bind(&cipher)
    .execute(&mut *tx)
    .await?;

    workflow_recipes::protect(&mut tx, user_id, &old.id, &references).await?;
    tx.commit().await?;
    Ok(Some(CanvasWorkflowRow {
        id: old.id,
        user_id: old.user_id,
        revision: next_rev,
        name,
        description,
        definition_json,
        recipe_cipher: cipher,
        created_at: old.created_at,
        updated_at: now,
    }))
}

pub async fn delete_workflow(pool: &SqlitePool, user_id: &str, id: &str) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let exists = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(1) FROM canvas_workflows WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    if exists == 0 {
        return Ok(false);
    }

    sqlx::query("DELETE FROM canvas_workflow_resources WHERE user_id=?1 AND (owner_id=?2 OR owner_id IN (SELECT id FROM canvas_workflow_runs WHERE user_id=?1 AND template_id=?2))").bind(user_id).bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM canvas_workflow_runs WHERE template_id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM canvas_workflow_revisions WHERE template_id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let res = sqlx::query("DELETE FROM canvas_workflows WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(res.rows_affected() > 0)
}

pub async fn get_workflow_run(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<CanvasWorkflowRunRow>, DbError> {
    let row = sqlx::query_as::<_, CanvasWorkflowRunRow>(
        "SELECT id, user_id, client_operation_id, template_id, \
         COALESCE(template_revision, 1) AS template_revision, \
         COALESCE(template_name, '') AS template_name, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(state_json, '{}') AS state_json, \
         COALESCE(status, '') AS status, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflow_runs WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn get_workflow_run_by_operation(
    pool: &SqlitePool,
    user_id: &str,
    client_operation_id: &str,
) -> Result<Option<CanvasWorkflowRunRow>, DbError> {
    let row = sqlx::query_as::<_, CanvasWorkflowRunRow>(
        "SELECT id, user_id, client_operation_id, template_id, \
         COALESCE(template_revision, 1) AS template_revision, \
         COALESCE(template_name, '') AS template_name, \
         COALESCE(definition_json, '{}') AS definition_json, \
         COALESCE(state_json, '{}') AS state_json, \
         COALESCE(status, '') AS status, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM canvas_workflow_runs WHERE user_id = ? AND client_operation_id = ?",
    )
    .bind(user_id)
    .bind(client_operation_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
pub async fn create_workflow_run_with_op(
    pool: &SqlitePool,
    user_id: &str,
    client_operation_id: Option<String>,
    template_id: &str,
    template_revision: i64,
    template_name: String,
    snapshot: impl Into<workflow_recipes::Snapshot>,
    state_json: String,
    status: String,
) -> Result<CanvasWorkflowRunRow, DbError> {
    let now = now_rfc3339();
    let workflow_recipes::Snapshot {
        definition: definition_json,
        cipher,
        references,
    } = snapshot.into();
    let op = client_operation_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let row = CanvasWorkflowRunRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        client_operation_id: op,
        template_id: template_id.to_string(),
        template_revision,
        template_name,
        definition_json: if definition_json.trim().is_empty() {
            "{}".to_string()
        } else {
            definition_json
        },
        state_json: if state_json.trim().is_empty() {
            "{}".to_string()
        } else {
            state_json
        },
        status,
        created_at: now.clone(),
        updated_at: now,
    };
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query(
        "INSERT INTO canvas_workflow_runs \
         (id, user_id, client_operation_id, request_hash, template_id, template_revision, \
          template_name, definition_json, recipe_cipher, state_json, status, created_at, updated_at) \
         VALUES (?, ?, ?, '', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.client_operation_id)
    .bind(&row.template_id)
    .bind(row.template_revision)
    .bind(&row.template_name)
    .bind(&row.definition_json)
    .bind(&cipher)
    .bind(&row.state_json)
    .bind(&row.status)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(&mut *tx)
    .await?;
    workflow_recipes::protect(&mut tx, user_id, &row.id, &references).await?;
    tx.commit().await?;
    Ok(row)
}

/// 状态、版本及原始快照必须仍与本次执行一致，避免取消或重试后旧执行器回写。
pub async fn transition_workflow_run(
    pool: &SqlitePool,
    row: &mut CanvasWorkflowRunRow,
    status: &str,
    state_json: String,
) -> Result<bool, DbError> {
    let mut db = pool.acquire().await?;
    transition_in(&mut db, row, status, state_json).await
}

async fn transition_in(
    db: &mut sqlx::SqliteConnection,
    row: &mut CanvasWorkflowRunRow,
    status: &str,
    state_json: String,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let allowed = crate::migration::NATIVE_WORKFLOW;
    let changed = sqlx::query(&format!(
        "UPDATE canvas_workflow_runs SET status = ?, state_json = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND status = ? AND updated_at = ? AND state_json = ? AND {allowed}",
    ))
    .bind(status)
    .bind(&state_json)
    .bind(&now)
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.status)
    .bind(&row.updated_at)
    .bind(&row.state_json)
    .execute(db)
    .await?;
    if changed.rows_affected() == 0 {
        return Ok(false);
    }
    row.status = status.to_string();
    row.state_json = state_json;
    row.updated_at = now;
    Ok(true)
}

pub async fn update_workflow_run_state(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    status: &str,
    state_json: &str,
) -> Result<Option<CanvasWorkflowRunRow>, DbError> {
    let now = now_rfc3339();
    let allowed = crate::migration::NATIVE_WORKFLOW;
    let res = sqlx::query(&format!(
        "UPDATE canvas_workflow_runs SET status = ?, state_json = ?, updated_at = ? \
         WHERE id = ? AND user_id = ? AND {allowed}",
    ))
    .bind(status)
    .bind(state_json)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get_workflow_run(pool, user_id, id).await
}

// ---------- Skills (Go `skills`: owner_id / name / instruction / version_label) ----------

pub async fn list_skills(pool: &SqlitePool, owner_id: &str) -> Result<Vec<SkillRow>, DbError> {
    let rows = sqlx::query_as::<_, SkillRow>(
        "SELECT id, COALESCE(owner_id, '') AS owner_id, \
         COALESCE(author_name, '') AS author_name, \
         COALESCE(name, '') AS name, \
         COALESCE(description, '') AS description, \
         COALESCE(instruction, '') AS instruction, \
         COALESCE(version_label, '1.0.0') AS version_label, \
         COALESCE(source_type, 'local') AS source_type, \
         COALESCE(status, 1) AS status, \
         COALESCE(source, 0) AS source, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM skills WHERE owner_id = ? ORDER BY updated_at DESC",
    )
    .bind(owner_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone)]
pub struct UpsertSkillInput {
    pub name: String,
    pub author_name: String,
    pub version_label: String,
    pub source_type: String,
    pub description: String,
    pub instruction: String,
    pub status: i64,
}

pub async fn upsert_skill(
    pool: &SqlitePool,
    owner_id: &str,
    input: UpsertSkillInput,
) -> Result<SkillRow, DbError> {
    let now = now_rfc3339();
    if let Some(mut existing) = sqlx::query_as::<_, SkillRow>(
        "SELECT id, COALESCE(owner_id, '') AS owner_id, \
         COALESCE(author_name, '') AS author_name, \
         COALESCE(name, '') AS name, \
         COALESCE(description, '') AS description, \
         COALESCE(instruction, '') AS instruction, \
         COALESCE(version_label, '1.0.0') AS version_label, \
         COALESCE(source_type, 'local') AS source_type, \
         COALESCE(status, 1) AS status, \
         COALESCE(source, 0) AS source, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM skills WHERE owner_id = ? AND name = ? LIMIT 1",
    )
    .bind(owner_id)
    .bind(&input.name)
    .fetch_optional(pool)
    .await?
    {
        existing.author_name = input.author_name;
        existing.version_label = input.version_label;
        existing.source_type = input.source_type;
        existing.description = input.description;
        existing.instruction = input.instruction;
        existing.status = input.status;
        existing.updated_at = now;
        sqlx::query(
            "UPDATE skills SET author_name = ?, version_label = ?, source_type = ?, \
             description = ?, instruction = ?, status = ?, updated_at = ? \
             WHERE id = ? AND owner_id = ?",
        )
        .bind(&existing.author_name)
        .bind(&existing.version_label)
        .bind(&existing.source_type)
        .bind(&existing.description)
        .bind(&existing.instruction)
        .bind(existing.status)
        .bind(&existing.updated_at)
        .bind(&existing.id)
        .bind(owner_id)
        .execute(pool)
        .await?;
        return Ok(existing);
    }

    let row = SkillRow {
        id: Uuid::new_v4().to_string(),
        owner_id: owner_id.to_string(),
        author_name: input.author_name,
        name: input.name,
        description: input.description,
        instruction: input.instruction,
        version_label: if input.version_label.trim().is_empty() {
            "1.0.0".to_string()
        } else {
            input.version_label
        },
        source_type: if input.source_type.trim().is_empty() {
            "local".to_string()
        } else {
            input.source_type
        },
        status: input.status,
        source: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO skills \
         (id, owner_id, author_name, name, description, instruction, version_label, \
          source_type, status, source, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.owner_id)
    .bind(&row.author_name)
    .bind(&row.name)
    .bind(&row.description)
    .bind(&row.instruction)
    .bind(&row.version_label)
    .bind(&row.source_type)
    .bind(row.status)
    .bind(row.source)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn delete_skill(pool: &SqlitePool, owner_id: &str, id: &str) -> Result<bool, DbError> {
    let res = sqlx::query("DELETE FROM skills WHERE id = ? AND owner_id = ?")
        .bind(id)
        .bind(owner_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

// ---------- Art Critique ----------

pub async fn list_art_critiques(
    pool: &SqlitePool,
    user_id: &str,
    target_id: Option<&str>,
) -> Result<Vec<ArtCritiqueRow>, DbError> {
    if let Some(tid) = target_id.filter(|s| !s.trim().is_empty()) {
        let rows = sqlx::query_as::<_, ArtCritiqueRow>(
            "SELECT id, user_id, target_type, target_id, score, summary, \
             COALESCE(issues_json, '[]') AS issues_json, status, \
             CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
             FROM art_critiques WHERE user_id = ? AND target_id = ? ORDER BY created_at DESC",
        )
        .bind(user_id)
        .bind(tid)
        .fetch_all(pool)
        .await?;
        return Ok(rows);
    }

    let rows = sqlx::query_as::<_, ArtCritiqueRow>(
        "SELECT id, user_id, target_type, target_id, score, summary, \
         COALESCE(issues_json, '[]') AS issues_json, status, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM art_critiques WHERE user_id = ? ORDER BY created_at DESC LIMIT 100",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_art_critique(
    pool: &SqlitePool,
    user_id: &str,
    target_type: String,
    target_id: String,
    score: i64,
    summary: String,
    issues_json: String,
) -> Result<ArtCritiqueRow, DbError> {
    let now = now_rfc3339();
    let row = ArtCritiqueRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        target_type: if target_type.trim().is_empty() {
            "canvas_node".to_string()
        } else {
            target_type
        },
        target_id,
        score: score.clamp(0, 100),
        summary,
        issues_json: if issues_json.trim().is_empty() {
            "[]".to_string()
        } else {
            issues_json
        },
        status: "reviewed".to_string(),
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO art_critiques \
         (id, user_id, target_type, target_id, score, summary, issues_json, status, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.target_type)
    .bind(&row.target_id)
    .bind(row.score)
    .bind(&row.summary)
    .bind(&row.issues_json)
    .bind(&row.status)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}
