//! 团队文档按 team_id 分区。写入、版本核对、历史和项目计数变更共用同一事务。

use crate::{
    DbError,
    models::{CanvasProjectRow, CanvasSnapshotRow},
};
use chrono::Utc;
use serde::Serialize;
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    id: String,
    name: String,
    status: String,
    revision: i64,
    canvas_count: i64,
}

pub async fn projects(pool: &SqlitePool, team: &str) -> Result<Vec<ProjectSummary>, DbError> {
    Ok(sqlx::query_as(
        "SELECT p.id, p.name, COALESCE(p.status, 'active') status, p.revision, COUNT(c.id) canvas_count
         FROM projects p LEFT JOIN canvas_projects c ON c.project_id=p.id AND c.user_id=p.user_id
         WHERE p.user_id=? GROUP BY p.id ORDER BY p.updated_at DESC, p.id",
    ).bind(team).fetch_all(pool).await?)
}

pub fn unique_conflict(error: DbError, message: &str) -> DbError {
    if matches!(&error, DbError::Sqlx(sqlx::Error::Database(e)) if e.is_unique_violation()) {
        return DbError::Conflict(message.into());
    }
    error
}

fn check_revision(actual: Option<i64>, expected: i64) -> Result<(), DbError> {
    match actual {
        None => Err(DbError::NotFound("项目或画布不存在".into())),
        Some(actual) if actual != expected => Err(DbError::RevisionConflict { expected, actual }),
        _ => Ok(()),
    }
}

pub async fn change_project(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    revision: i64,
    new_name: Option<&str>,
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let current = sqlx::query_scalar("SELECT revision FROM projects WHERE user_id=? AND id=?")
        .bind(team)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    check_revision(current, revision)?;
    let now = Utc::now().to_rfc3339();
    if let Some(name) = new_name {
        sqlx::query(
            "UPDATE projects SET name=?,revision=revision+1,updated_at=? WHERE user_id=? AND id=?",
        )
        .bind(name)
        .bind(now)
        .bind(team)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| unique_conflict(e.into(), "团队中已有同名项目"))?;
    } else {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=? AND status IN ('queued','running')
             AND (project_id=? OR project_id IN (SELECT id FROM canvas_projects WHERE user_id=? AND project_id=?)))",
        ).bind(team).bind(id).bind(team).bind(id).fetch_one(&mut *tx).await?;
        if active {
            return Err(DbError::Conflict("项目仍有进行中的生成任务".into()));
        }
        // 移除项目时保留画布，原编辑页的旧版本不能重新写入项目归属。
        sqlx::query(
            "UPDATE canvas_projects SET project_id='', updated_at=?, revision=revision+1,
             payload_json=json_remove(payload_json, '$.projectId', '$.workspaceProjectId')
             WHERE user_id=? AND project_id=?",
        )
        .bind(now)
        .bind(team)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM project_asset_links WHERE project_id=?").bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM project_asset_folders WHERE project_id=?").bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM canvas_unit_links WHERE project_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM project_units WHERE project_id=?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM projects WHERE user_id=? AND id=?")
            .bind(team)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasSummary {
    id: String,
    title: String,
    project_id: String,
    revision: i64,
    created_at: String,
    updated_at: String,
    #[serde(skip)]
    pub preview_nodes: String,
}

pub async fn canvases(pool: &SqlitePool, team: &str) -> Result<Vec<CanvasSummary>, DbError> {
    // 无封面时卡片用节点位置和尺寸生成缩略布局，列表不返回提示词、时间线或聊天记录。
    Ok(sqlx::query_as(
        "SELECT id, COALESCE(title,'') title, COALESCE(project_id,'') project_id, revision,
         CAST(created_at AS TEXT) created_at, CAST(updated_at AS TEXT) updated_at,
         (SELECT json_group_array(json_object(
           'id',n.value->>'id','type',n.value->>'type',
           'title',COALESCE(n.value->>'title',''),
           'position',json_object('x',COALESCE(n.value->>'$.position.x',0),'y',COALESCE(n.value->>'$.position.y',0)),
           'width',n.value->>'width','height',n.value->>'height',
           'metadata',json_object('storageKey',n.value->>'$.metadata.storageKey',
             'videoPreview',json_object('storageKey',n.value->>'$.metadata.videoPreview.storageKey'))
         )) FROM json_each(c.payload_json,'$.nodes') n WHERE n.type='object') preview_nodes
         FROM canvas_projects c WHERE user_id=? ORDER BY updated_at DESC,id",
    ).bind(team).fetch_all(pool).await?)
}

pub async fn canvas_revision(pool: &SqlitePool, team: &str, id: &str) -> Result<i64, DbError> {
    sqlx::query_scalar("SELECT revision FROM canvas_projects WHERE user_id=? AND id=?")
        .bind(team)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound("画布不存在".into()))
}

pub async fn history(
    pool: &SqlitePool,
    team: &str,
    id: &str,
) -> Result<Vec<CanvasSnapshotRow>, DbError> {
    // 列表只需要快照元数据，避免读出全部历史大文档。
    Ok(sqlx::query_as(
        "SELECT id,canvas_id,user_id,revision,title,node_count,connection_count,payload_bytes,
         '' payload_json,reason,CAST(content_updated_at AS TEXT) content_updated_at,
         CAST(created_at AS TEXT) created_at FROM canvas_snapshots
         WHERE user_id=? AND canvas_id=? ORDER BY revision DESC LIMIT 20",
    )
    .bind(team)
    .bind(id)
    .fetch_all(pool)
    .await?)
}

pub(crate) async fn capture(
    db: &mut SqliteConnection,
    before: &CanvasProjectRow,
    now: &str,
    restore: bool,
) -> Result<(), DbError> {
    let inserted = sqlx::query(
        "INSERT INTO canvas_snapshots
         (id,canvas_id,user_id,revision,title,node_count,connection_count,payload_bytes,
          payload_json,reason,content_updated_at,created_at)
         SELECT ?,id,user_id,revision,title,COALESCE(json_array_length(payload_json,'$.nodes'),0),
           COALESCE(json_array_length(payload_json,'$.connections'),0),length(CAST(payload_json AS BLOB)),
           payload_json,?,updated_at,? FROM canvas_projects
         WHERE user_id=? AND id=? AND revision=? AND (? OR NOT EXISTS (
           SELECT 1 FROM canvas_snapshots WHERE user_id=? AND canvas_id=?
           AND datetime(created_at)>datetime(?, '-5 minutes')
         )) ON CONFLICT(canvas_id,revision) DO NOTHING",
    )
    .bind(Uuid::new_v4().to_string()).bind(if restore { "before_restore" } else { "automatic" })
    .bind(now).bind(&before.user_id).bind(&before.id).bind(before.revision)
    .bind(restore).bind(&before.user_id).bind(&before.id).bind(now)
    .execute(&mut *db).await?;
    if inserted.rows_affected() > 0 {
        sqlx::query(
            "DELETE FROM canvas_snapshots WHERE id IN (
               SELECT id FROM (
                 SELECT id, row_number() OVER newer AS position, SUM(payload_bytes) OVER newer AS total
                 FROM canvas_snapshots WHERE user_id=? AND canvas_id=?
                 WINDOW newer AS (ORDER BY revision DESC)
               ) WHERE position>20 OR (position>1 AND total>134217728)
             )",
        ).bind(&before.user_id).bind(&before.id).execute(db).await?;
    }
    Ok(())
}

pub(crate) async fn missing_resource(
    db: &mut SqliteConnection,
    team: &str,
    ids: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM json_each(?) ref WHERE NOT EXISTS (
          SELECT 1 FROM resources r WHERE r.id=ref.value AND r.user_id=? AND r.status='ready'
        ))",
    )
    .bind(ids)
    .bind(team)
    .fetch_one(db)
    .await
}

async fn touch_project(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
    now: &str,
) -> Result<(), DbError> {
    if id.is_empty() {
        return Ok(());
    }
    let changed = sqlx::query(
        "UPDATE projects SET revision=revision+1,updated_at=? WHERE user_id=? AND id=? AND status='active'",
    ).bind(now).bind(team).bind(id).execute(db).await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::NotFound("团队项目不存在或已归档".into()));
    }
    Ok(())
}

async fn has_table(db: &mut SqliteConnection, name: &str) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
    )
    .bind(name)
    .fetch_one(db)
    .await?)
}

// 在 Go v59 导入库上，待结算记录也会占用节点，即使对应任务刚刚结束。
async fn protect_generation(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
    next: Option<&str>,
) -> Result<(), DbError> {
    let mut bindings: Vec<(String, String)> = sqlx::query_as(
        "SELECT b.node_id,b.task_id FROM task_bindings b
         JOIN tasks t ON t.user_id=b.user_id AND t.id=b.task_id
         WHERE b.user_id=? AND b.canvas_project_id=? AND t.status IN ('queued','running')",
    )
    .bind(team)
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    if has_table(db, "dxtv_team_generation_charges").await? {
        let charges: Vec<(String,String)> = sqlx::query_as(
            "SELECT c.node_id,c.task_id FROM dxtv_team_generation_charges c
             LEFT JOIN tasks t ON t.user_id=c.team_id AND t.id=c.task_id
             WHERE c.team_id=? AND c.canvas_id=? AND (c.status='reserved' OR t.status IN ('queued','running'))",
        ).bind(team).bind(id).fetch_all(&mut *db).await?;
        bindings.extend(charges);
    }
    for (node, task) in bindings {
        let Some(document) = next else {
            return Err(DbError::Conflict("画布仍有进行中或待结算的生成任务".into()));
        };
        let replaced: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM canvas_projects p,json_each(p.payload_json, '$.nodes') n
             WHERE p.user_id=? AND p.id=? AND n.value->>'id'=? AND n.value->>'$.metadata.taskId'=?
             AND 1<>(SELECT count(*) FROM json_each(?,'$.nodes') m WHERE m.value->>'id'=n.value->>'id'
             AND m.value->>'type'=n.value->>'type' AND m.value->>'$.metadata.taskId'=n.value->>'$.metadata.taskId'))",
        ).bind(team).bind(id).bind(node).bind(task).bind(document).fetch_one(&mut *db).await?;
        if replaced {
            return Err(DbError::Conflict(
                "生成节点仍在处理或积分核对中，暂不能删除或替换".into(),
            ));
        }
    }
    Ok(())
}

pub async fn save_canvas(
    pool: &SqlitePool,
    row: CanvasProjectRow,
    project: Option<String>,
    restore: bool,
) -> Result<CanvasProjectRow, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row = save_canvas_tx(&mut tx, row, project, restore).await?;
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn save_canvas_tx(
    tx: &mut SqliteConnection,
    mut row: CanvasProjectRow,
    project: Option<String>,
    restore: bool,
) -> Result<CanvasProjectRow, DbError> {
    let current =
        sqlx::query_scalar("SELECT revision FROM canvas_projects WHERE user_id=? AND id=?")
            .bind(&row.user_id)
            .bind(&row.id)
            .fetch_optional(&mut *tx)
            .await?;
    check_revision(current, row.revision)?;
    let document: serde_json::Value = serde_json::from_str(&row.payload_json)
        .map_err(|_| DbError::Invalid("画布内容无效".into()))?;
    if document["nodes"].as_array().is_some_and(|nodes| nodes.iter().any(|n| !n["metadata"]["artCritique"].is_null())) {
        let previous: String = sqlx::query_scalar("SELECT payload_json FROM canvas_projects WHERE user_id=? AND id=?")
            .bind(&row.user_id).bind(&row.id).fetch_one(&mut *tx).await?;
        let prior = serde_json::from_str(&previous).map_err(|_| DbError::Conflict("原画布内容不可读".into()))?;
        crate::repo_team_art::validate_nodes(Some(&prior), &document["nodes"])?;
    }
    let now = Utc::now().to_rfc3339();
    if let Some(target) = project {
        if target == row.project_id {
            return Ok(row);
        }
        touch_project(tx, &row.user_id, &row.project_id, &now).await?;
        touch_project(tx, &row.user_id, &target, &now).await?;
        sqlx::query("DELETE FROM canvas_unit_links WHERE canvas_id=? AND project_id=?")
            .bind(&row.id)
            .bind(&row.project_id)
            .execute(&mut *tx)
            .await?;
        row.project_id = target;
    } else {
        protect_generation(tx, &row.user_id, &row.id, Some(&row.payload_json)).await?;
        capture(tx, &row, &now, restore).await?;
    }
    sqlx::query(
        "UPDATE canvas_projects SET title=?,payload_json=?,project_id=?,updated_at=?,revision=revision+1
         WHERE user_id=? AND id=? AND revision=?",
    ).bind(&row.title).bind(&row.payload_json).bind(&row.project_id).bind(&now)
        .bind(&row.user_id).bind(&row.id).bind(row.revision).execute(&mut *tx).await?;
    row.updated_at = now;
    row.revision += 1;
    Ok(row)
}

pub async fn delete_canvas(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    revision: i64,
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (actual, project): (i64, String) = sqlx::query_as(
        "SELECT revision,COALESCE(project_id,'') FROM canvas_projects WHERE user_id=? AND id=?",
    )
    .bind(team)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| DbError::NotFound("画布不存在".into()))?;
    check_revision(Some(actual), revision)?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=? AND project_id=? AND status IN ('queued','running'))",
    ).bind(team).bind(id).fetch_one(&mut *tx).await?;
    if active {
        return Err(DbError::Conflict("画布仍有进行中的生成任务".into()));
    }
    protect_generation(&mut tx, team, id, None).await?;
    let has_drawing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM canvas_projects p,json_each(p.payload_json,'$.nodes') n
          WHERE p.user_id=? AND p.id=? AND (n.value->>'type'='drawing' OR n.value->>'$.metadata.drawingId'<>''))",
    ).bind(team).bind(id).fetch_one(&mut *tx).await?;
    if has_drawing || (has_table(&mut tx,"canvas_drawings").await? && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT 1 FROM canvas_drawings WHERE user_id=? AND canvas_id=? AND deleted_at IS NULL)",
    ).bind(team).bind(id).fetch_one(&mut *tx).await?) {
        return Err(DbError::Conflict("请先保留团队绘图和成员草稿，暂不能删除此画布".into()));
    }
    touch_project(&mut tx, team, &project, &Utc::now().to_rfc3339()).await?;
    sqlx::query("DELETE FROM canvas_snapshots WHERE user_id=? AND canvas_id=?")
        .bind(team)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM canvas_unit_links WHERE canvas_id=?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM canvas_projects WHERE user_id=? AND id=? AND revision=?")
        .bind(team)
        .bind(id)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
