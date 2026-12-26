//! 资源与素材删除前引用检查（遵循 AGENTS.md 第 4 节：有引用则保留并返回来源）。

use crate::DbError;
use serde::Serialize;
use sqlx::SqlitePool;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EntityReference {
    pub entity_type: String,
    pub entity_id: String,
    pub label: String,
}

fn like_pattern(id: &str) -> String {
    let escaped = id
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

pub async fn find_resource_references(
    pool: &SqlitePool,
    user_id: &str,
    resource_id: &str,
) -> Result<Vec<EntityReference>, DbError> {
    let mut refs = Vec::new();
    let pat = like_pattern(resource_id);

    let projects: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(name, '') FROM projects WHERE user_id = ? AND cover_resource_id = ?",
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(pool)
    .await?;
    for (id, name) in projects {
        refs.push(EntityReference {
            entity_type: "project".to_string(),
            entity_id: id,
            label: name,
        });
    }

    let canvases: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM canvas_projects \
         WHERE user_id = ? AND payload_json LIKE ? ESCAPE '\\'",
    )
    .bind(user_id)
    .bind(&pat)
    .fetch_all(pool)
    .await?;
    for (id, title) in canvases {
        refs.push(EntityReference {
            entity_type: "canvas_project".to_string(),
            entity_id: id,
            label: title,
        });
    }

    let snapshots: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM canvas_snapshots \
         WHERE user_id = ? AND payload_json LIKE ? ESCAPE '\\'",
    )
    .bind(user_id)
    .bind(&pat)
    .fetch_all(pool)
    .await?;
    for (id, title) in snapshots {
        refs.push(EntityReference {
            entity_type: "canvas_snapshot".to_string(),
            entity_id: id,
            label: title,
        });
    }

    // 工作流历史版本和运行中间产物都可复用；按准确的资源字段匹配，忽略同名文本。
    let workflows: Vec<(String, String, String)> = sqlx::query_as(
        r#"WITH documents(kind, owner, name, body) AS (
            SELECT 'canvas_workflow', id, name, definition_json FROM canvas_workflows WHERE user_id = ?1
            UNION ALL
            SELECT 'canvas_workflow', template_id, name, definition_json FROM canvas_workflow_revisions WHERE user_id = ?1
            UNION ALL
            SELECT 'canvas_workflow_run', id, template_name, state_json FROM canvas_workflow_runs WHERE user_id = ?1
            UNION ALL
            SELECT 'canvas_workflow_run', id, template_name, definition_json FROM canvas_workflow_runs WHERE user_id = ?1
        )
        SELECT DISTINCT kind, owner, COALESCE(name, '') FROM documents
        WHERE instr(body, ?2) > 0 AND EXISTS (
            SELECT 1 FROM json_tree(CASE WHEN json_valid(body) THEN body ELSE '{}' END)
            WHERE (key = 'resourceId' AND atom = ?2) OR (key = 'storageKey' AND atom = 'resource:' || ?2)
        )"#,
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(pool)
    .await?;
    for (kind, id, name) in workflows {
        refs.push(EntityReference { entity_type: kind, entity_id: id, label: name });
    }

    let assets: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM assets \
         WHERE user_id = ? AND payload_json LIKE ? ESCAPE '\\'",
    )
    .bind(user_id)
    .bind(&pat)
    .fetch_all(pool)
    .await?;
    for (id, title) in assets {
        refs.push(EntityReference {
            entity_type: "asset".to_string(),
            entity_id: id,
            label: title,
        });
    }

    let tasks: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(type, '') FROM tasks \
         WHERE user_id = ? AND (input_json LIKE ? ESCAPE '\\' OR result_json LIKE ? ESCAPE '\\')",
    )
    .bind(user_id)
    .bind(&pat)
    .bind(&pat)
    .fetch_all(pool)
    .await?;
    for (id, kind) in tasks {
        refs.push(EntityReference {
            entity_type: "task".to_string(),
            entity_id: id,
            label: kind,
        });
    }

    let bindings: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(canvas_project_id, '') FROM task_bindings \
         WHERE user_id = ? AND delivered_resource_id = ?",
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(pool)
    .await?;
    for (id, canvas_id) in bindings {
        refs.push(EntityReference {
            entity_type: "task_binding".to_string(),
            entity_id: id,
            label: canvas_id,
        });
    }

    let voices: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(name, '') FROM voice_profiles \
         WHERE user_id = ? AND sample_resource_id = ?",
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(pool)
    .await?;
    for (id, name) in voices {
        refs.push(EntityReference {
            entity_type: "voice_profile".to_string(),
            entity_id: id,
            label: name,
        });
    }

    let folders: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(name, '') FROM canvas_library_folders \
         WHERE user_id = ? AND deleted_at IS NULL AND cover_resource_id = ?",
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(pool)
    .await?;
    for (id, name) in folders {
        refs.push(EntityReference {
            entity_type: "canvas_library_folder".to_string(),
            entity_id: id,
            label: name,
        });
    }

    Ok(refs)
}

pub async fn find_asset_references(
    pool: &SqlitePool,
    user_id: &str,
    asset_id: &str,
) -> Result<Vec<EntityReference>, DbError> {
    let mut refs = Vec::new();
    let pat = like_pattern(asset_id);

    let canvases: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM canvas_projects \
         WHERE user_id = ? AND payload_json LIKE ? ESCAPE '\\'",
    )
    .bind(user_id)
    .bind(&pat)
    .fetch_all(pool)
    .await?;
    for (id, title) in canvases {
        refs.push(EntityReference {
            entity_type: "canvas_project".to_string(),
            entity_id: id,
            label: title,
        });
    }

    let tasks: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(type, '') FROM tasks \
         WHERE user_id = ? AND (input_json LIKE ? ESCAPE '\\' OR result_json LIKE ? ESCAPE '\\')",
    )
    .bind(user_id)
    .bind(&pat)
    .bind(&pat)
    .fetch_all(pool)
    .await?;
    for (id, kind) in tasks {
        refs.push(EntityReference {
            entity_type: "task".to_string(),
            entity_id: id,
            label: kind,
        });
    }

    let bindings: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(canvas_project_id, '') FROM task_bindings \
         WHERE user_id = ? AND delivered_asset_id = ?",
    )
    .bind(user_id)
    .bind(asset_id)
    .fetch_all(pool)
    .await?;
    for (id, canvas_id) in bindings {
        refs.push(EntityReference {
            entity_type: "task_binding".to_string(),
            entity_id: id,
            label: canvas_id,
        });
    }

    Ok(refs)
}
