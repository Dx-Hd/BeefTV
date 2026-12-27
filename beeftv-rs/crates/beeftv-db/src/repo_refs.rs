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
    resource_references_in(&mut *pool.acquire().await?, user_id, resource_id).await
}

pub(crate) async fn resource_references_in(
    db: &mut sqlx::SqliteConnection,
    user_id: &str,
    resource_id: &str,
) -> Result<Vec<EntityReference>, DbError> {
    let mut refs = Vec::new();
    let pat = like_pattern(resource_id);

    for slot in crate::repo_features::appearance_refs(db, user_id, resource_id).await? {
        refs.push(EntityReference {
            entity_type: "appearance".into(),
            entity_id: slot,
            label: "站点外观".into(),
        });
    }

    let bound:Vec<(String,String,String)>=sqlx::query_as(
        "SELECT 'canvas_drawing',d.drawing_id,COALESCE(c.title,'') FROM canvas_drawings d
         JOIN canvas_projects c ON c.id=d.canvas_id AND c.user_id=d.user_id
         WHERE d.user_id=?1 AND d.deleted_at IS NULL AND (d.preview_resource_id=?2 OR d.render_resource_id=?2)
         UNION SELECT 'character_version',v.id,COALESCE(a.title,'') FROM asset_versions v
         JOIN assets a ON a.id=v.asset_id JOIN asset_representations r ON r.asset_version_id=v.id
         WHERE a.user_id=?1 AND r.resource_id=?2
         UNION SELECT 'character_version',v.id,COALESCE(a.title,'') FROM asset_versions v
         JOIN assets a ON a.id=v.asset_id
         WHERE a.user_id=?1 AND (instr(v.definition_json,?2)>0 OR EXISTS (
             SELECT 1 FROM asset_representations r WHERE r.asset_version_id=v.id AND instr(r.metadata_json,?2)>0))
         UNION SELECT 'project',p.id,coalesce(p.name,'') FROM projects p
         WHERE p.user_id=?1 AND instr(p.style_profile_json,?2)>0
         UNION SELECT 'team_review',id,'团队审片' FROM dxtv_team_art_critique_runs
         WHERE team_id=?1 AND resource_id=?2
         UNION SELECT 'ark_private_asset',id,'方舟私有资产' FROM ark_private_asset_bindings
         WHERE user_id=?1 AND resource_id=?2
         UNION SELECT 'character_voice',v.id,COALESCE(a.title,'') FROM asset_versions v
         JOIN assets a ON a.id=v.asset_id JOIN character_voice_bindings b ON b.asset_version_id=v.id
         JOIN voice_profiles p ON p.id=b.voice_profile_id AND p.user_id=a.user_id
         WHERE a.user_id=?1 AND p.sample_resource_id=?2
         UNION SELECT 'shot_artifact',r.id,coalesce(s.title,'') FROM shot_artifacts r
         JOIN shots s ON s.id=r.shot_id AND s.project_id=r.project_id
         JOIN projects p ON p.id=r.project_id WHERE p.user_id=?1 AND r.resource_id=?2
         UNION SELECT 'style_profile',s.id,coalesce(s.name,'') FROM style_profiles s
         WHERE s.user_id=?1 AND EXISTS(SELECT 1 FROM json_tree(CASE WHEN json_valid(s.profile_json) THEN s.profile_json ELSE '{}' END) jt
             WHERE jt.type='text' AND (
               (jt.path LIKE '%.referenceResourceIds' AND trim(jt.value)=?2)
               OR ((jt.key IN ('coverUrl','sourceUrl','source') OR jt.path LIKE '%.referenceUrls')
                   AND (trim(jt.value)='resource:'||?2
                        OR instr(rtrim(jt.value)||'/', '/api/resources/'||?2||'/')>0
                        OR instr(jt.value, '/api/resources/'||?2||'?')>0
                        OR instr(jt.value, '/api/resources/'||?2||'#')>0))))",
    ).bind(user_id).bind(resource_id).fetch_all(&mut *db).await?;
    for (entity_type, entity_id, label) in bound {
        refs.push(EntityReference {
            entity_type,
            entity_id,
            label,
        });
    }
    let projects: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(name, '') FROM projects WHERE user_id = ? AND cover_resource_id = ?",
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
    .await?;
    for (id, title) in canvases {
        refs.push(EntityReference {
            entity_type: "canvas_project".to_string(),
            entity_id: id,
            label: title,
        });
    }

    let snapshots: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM canvas_snapshots s
         WHERE user_id=? AND (payload_json LIKE ? ESCAPE '\\' OR EXISTS(
             SELECT 1 FROM canvas_snapshot_resources r WHERE r.snapshot_id=s.id AND r.resource_id=?))",
    )
    .bind(user_id)
    .bind(&pat)
    .bind(resource_id)
    .fetch_all(&mut *db)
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
            SELECT 'creation_conversation',conversation_id,json_extract(document,'$.title'),document
                FROM creation_conversations WHERE user_id=?1 AND deleted=0 AND json_valid(document)
            UNION ALL
            SELECT 'creation_run',id,'独立创作',state_json FROM creation_runs WHERE user_id=?1
            UNION ALL
            SELECT 'creation_run',id,'已确认方案',approved_operations_json FROM creation_runs WHERE user_id=?1
            UNION ALL
            SELECT 'creation_submission',id,'创作提交',request_json FROM creation_submissions WHERE user_id=?1 AND revoked_at IS NULL
            UNION ALL
            SELECT 'canvas_workflow', id, name, definition_json FROM canvas_workflows WHERE user_id = ?1
            UNION ALL
            SELECT 'canvas_workflow', template_id, name, definition_json FROM canvas_workflow_revisions WHERE user_id = ?1
            UNION ALL
            SELECT 'canvas_workflow_run', id, template_name, state_json FROM canvas_workflow_runs WHERE user_id = ?1
            UNION ALL
            SELECT 'canvas_workflow_run', id, template_name, definition_json FROM canvas_workflow_runs WHERE user_id = ?1
            UNION ALL SELECT 'canvas_workflow_run',id,'团队工作流',state_json FROM team_workflow_journal WHERE team_id=?1
            UNION ALL SELECT 'assistant_turn',id,'助手请求',input_json FROM rs_assistant_turns WHERE user_id=?1
            UNION ALL SELECT 'assistant_turn',id,'助手回复',output_json FROM rs_assistant_turns WHERE user_id=?1
            UNION ALL SELECT 'operation',op_id,'操作结果',result_json FROM operation_receipts WHERE user_id=?1
            UNION ALL SELECT 'operation',id,'生成指令',order_json FROM operation_generation_orders WHERE user_id=?1
            UNION ALL SELECT 'team_assistant',id,'团队助手',state FROM team_ai_turns WHERE team_id=?1
            UNION ALL SELECT 'team_operation',operation_id,'团队操作回执',result_json FROM team_ai_receipts WHERE team_id=?1
        )
        SELECT DISTINCT kind, owner, COALESCE(name, '') FROM documents
        WHERE instr(body, ?2) > 0 AND EXISTS (
            SELECT 1 FROM json_tree(CASE WHEN json_valid(body) THEN body ELSE '{}' END)
            WHERE (key IN ('resourceId','sampleResourceId','referenceResourceId') AND atom = ?2)
                 OR ((path LIKE '%.resourceIds' OR path LIKE '%.referenceResourceIds') AND atom=?2)
                 OR (key IN ('storageKey','artifactRef','providerArtifactRef','content','url','dataUrl','coverUrl','previewContent') AND atom = 'resource:' || ?2)
                 OR (instr(atom,'/api/resources/'||?2||'/')>0 AND (key IN ('url','content','coverUrl','imageUrl','audioUrl','videoUrl','referenceUrl') OR path LIKE '%.resultUrls'))
        )
        UNION SELECT CASE WHEN w.id IS NOT NULL THEN 'canvas_workflow' ELSE 'canvas_workflow_run' END,
            r.owner_id,COALESCE(w.name,c.template_name,'工作流') FROM canvas_workflow_resources r
            LEFT JOIN canvas_workflows w ON w.user_id=r.user_id AND w.id=r.owner_id
            LEFT JOIN canvas_workflow_runs c ON c.user_id=r.user_id AND c.id=r.owner_id
            WHERE r.user_id=?1 AND r.resource_id=?2"#,
    )
    .bind(user_id)
    .bind(resource_id)
    .fetch_all(&mut *db)
    .await?;
    for (kind, id, name) in workflows {
        refs.push(EntityReference {
            entity_type: kind,
            entity_id: id,
            label: name,
        });
    }

    let assets: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM assets \
         WHERE user_id = ? AND payload_json LIKE ? ESCAPE '\\'",
    )
    .bind(user_id)
    .bind(&pat)
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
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
    asset_references_in(&mut *pool.acquire().await?, user_id, asset_id).await
}

pub(crate) async fn asset_references_in(
    db: &mut sqlx::SqliteConnection,
    user_id: &str,
    asset_id: &str,
) -> Result<Vec<EntityReference>, DbError> {
    let mut refs = Vec::new();
    let pat = like_pattern(asset_id);
    let linked: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT 'shot',s.id,coalesce(s.title,'') FROM shot_asset_references r
         JOIN asset_versions v ON v.id=r.asset_version_id JOIN shots s ON s.id=r.shot_id
         JOIN projects p ON p.id=s.project_id WHERE p.user_id=?1 AND v.asset_id=?2
         UNION SELECT 'canvas_snapshot',id,coalesce(title,'') FROM canvas_snapshots
         WHERE user_id=?1 AND instr(payload_json,?2)>0 AND EXISTS(
           SELECT 1 FROM json_tree(CASE WHEN json_valid(payload_json) THEN payload_json ELSE '{}' END)
           WHERE (key IN ('assetId','sourceAssetId') OR path LIKE '%.assetIds') AND atom=?2)
         UNION SELECT 'asset_candidate',a.id,coalesce(a.name,'') FROM project_asset_candidates a
         JOIN projects p ON p.id=a.project_id WHERE p.user_id=?1 AND a.resolved_asset_id=?2",
    )
    .bind(user_id)
    .bind(asset_id)
    .fetch_all(&mut *db)
    .await?;
    refs.extend(
        linked
            .into_iter()
            .map(|(entity_type, entity_id, label)| EntityReference {
                entity_type,
                entity_id,
                label,
            }),
    );
    let projects:Vec<(String,String)>=sqlx::query_as(
        "SELECT p.id,COALESCE(p.name,'') FROM projects p JOIN project_asset_links l ON p.id=l.project_id
         WHERE p.user_id=? AND l.asset_id=?",
    ).bind(user_id).bind(asset_id).fetch_all(&mut *db).await?;
    for (entity_id, label) in projects {
        refs.push(EntityReference {
            entity_type: "project".into(),
            entity_id,
            label,
        });
    }

    let canvases: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(title, '') FROM canvas_projects \
         WHERE user_id = ? AND payload_json LIKE ? ESCAPE '\\'",
    )
    .bind(user_id)
    .bind(&pat)
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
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
    .fetch_all(&mut *db)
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
