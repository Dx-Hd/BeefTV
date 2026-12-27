//! 项目摘要、工作区和制作上下文在同一 SQLite 快照中读取。
use super::*;
use crate::{
    models::TaskRow, repo_project_assets as assets, repo_project_shots as shots,
    repo_project_workflows as workflows,
};
use sqlx::{FromRow, types::Json};
use std::collections::{HashMap, HashSet};

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    #[sqlx(flatten)]
    project: ProjectRow,
    canvas_count: i64,
    asset_count: i64,
    unit_count: i64,
    completed_unit_count: i64,
}

const COUNTS:&str="(SELECT count(*) FROM canvas_projects c WHERE c.user_id=p.user_id AND c.project_id=p.id) canvas_count,
    (SELECT count(*) FROM project_asset_links l JOIN assets a ON a.id=l.asset_id AND a.user_id=p.user_id WHERE l.project_id=p.id) asset_count,
    (SELECT count(*) FROM project_units u WHERE u.project_id=p.id) unit_count,
    (SELECT count(*) FROM project_units u WHERE u.project_id=p.id AND u.status='completed') completed_unit_count";

#[derive(Default)]
pub struct ProjectListFilter<'a> {
    pub search: &'a str,
    pub status: &'a str,
    pub sort: &'a str,
}

pub async fn project_summaries(
    pool: &SqlitePool,
    user: &str,
    page: i64,
    size: i64,
    filter: ProjectListFilter<'_>,
) -> Result<Value> {
    if page < 1 || size == 0 || size < -1 {
        return Err(DbError::Invalid("项目分页参数无效".into()));
    }
    let status = match filter.status {
        "all" | "" => "",
        "active" | "archived" => filter.status,
        _ => return Err(DbError::Invalid("项目状态无效".into())),
    };
    let offset = (page - 1)
        .checked_mul(size.max(0))
        .ok_or_else(|| DbError::Invalid("项目分页参数过大".into()))?;
    let search = filter.search.trim().to_lowercase();
    let conditions="user_id=?1 AND (?2='' OR status=?2)
        AND (?3='' OR instr(lower(name),?3)>0 OR instr(lower(description),?3)>0
             OR instr(lower(style_preset_id),?3)>0 OR
             instr(lower(CASE WHEN json_valid(style_profile_json) THEN json_extract(style_profile_json,'$.title') END),?3)>0)";
    let order=match filter.sort {
        "name"=>"name COLLATE NOCASE,id",
        "progress"=>"(SELECT round(coalesce(sum(u.status='completed')*100.0/count(*),0))
            FROM project_units u WHERE u.project_id=projects.id) DESC, julianday(updated_at) DESC,updated_at DESC,id",
        _=>"julianday(updated_at) DESC,updated_at DESC,id",
    };
    let mut tx = pool.begin().await?;
    let total: i64 =
        sqlx::query_scalar(&format!("SELECT count(*) FROM projects WHERE {conditions}"))
            .bind(user)
            .bind(status)
            .bind(&search)
            .fetch_one(&mut *tx)
            .await?;
    let rows = sqlx::query_as::<_, Summary>(&format!(
        "SELECT p.*, {COUNTS} FROM ({PROJECT_SELECT}
         WHERE {conditions} ORDER BY {order} LIMIT ?4 OFFSET ?5) p"
    ))
    .bind(user)
    .bind(status)
    .bind(search)
    .bind(size)
    .bind(offset)
    .fetch_all(&mut *tx)
    .await?;
    if rows
        .iter()
        .any(|row| row.project.id.is_empty() || row.project.revision < 1)
    {
        return Err(DbError::Conflict("项目缺少有效的本地修订版本".into()));
    }
    tx.commit().await?;
    Ok(json!({
        "projects":rows,"page":page,"pageSize":if size<0 {total} else {size},
        "total":total,"hasMore":size>0 && offset.saturating_add(size)<total
    }))
}

pub async fn project_overview(pool: &SqlitePool, user: &str, id: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    context::owned(&mut tx, user, id).await?;
    let Json(mut metrics):Json<Value>=sqlx::query_scalar(&format!(
        "SELECT json_object('unitCount',unit_count,'completedUnitCount',completed_unit_count,'canvasCount',canvas_count,'assetCount',asset_count,
        'workflowCount',(SELECT count(*) FROM workflow_instances WHERE project_id=?1),
        'totalWordCount',(SELECT coalesce(sum(word_count),0) FROM project_units WHERE project_id=?1),
        'unitsWithoutText',(SELECT count(*) FROM project_units WHERE project_id=?1 AND word_count=0),
        'unitsWithoutShots',(SELECT count(*) FROM project_units u WHERE u.project_id=?1 AND u.status!='draft' AND NOT EXISTS
          (SELECT 1 FROM shots s WHERE s.project_id=?1 AND s.unit_id=u.id)),
        'shotCount',(SELECT count(*) FROM shots WHERE project_id=?1),
        'pendingCandidateCount',(SELECT count(*) FROM project_asset_candidates WHERE project_id=?1 AND status='pending_confirmation'),
        'readyStoryboardCount',(SELECT count(DISTINCT shot_id) FROM shot_artifacts WHERE project_id=?1 AND type='storyboard' AND selected=1 AND status='ready'),
        'readyPrevizCount',(SELECT count(DISTINCT shot_id) FROM shot_artifacts WHERE project_id=?1 AND type='action_board' AND selected=1 AND status='ready'),
        'readyVideoCount',(SELECT count(DISTINCT shot_id) FROM shot_artifacts WHERE project_id=?1 AND type='video' AND selected=1 AND status='ready'),
        'staleArtifactCount',(SELECT count(*) FROM shot_artifacts WHERE project_id=?1 AND status='stale'),
        'renderSucceededCount',(SELECT count(*) FROM tasks WHERE user_id=?2 AND project_id=?1 AND type='timeline_render' AND status='succeeded'))
        FROM (SELECT {COUNTS} FROM projects p WHERE p.id=?1 AND p.user_id=?2)"
    )).bind(id).bind(user).fetch_one(&mut *tx).await?;
    metrics["taskCount"] = json!(workflows::task_count(&mut tx, user, id).await?);
    let rows:Vec<Json<Value>>=sqlx::query_scalar(
        "SELECT json_object('unit',json_object('id',u.id,'projectId',u.project_id,'parentId',coalesce(u.parent_id,''),'kind',u.kind,
         'title',u.title,'sourceText','','wordCount',coalesce(u.word_count,0),'status',u.status,'position',u.position,
         'createdAt',u.created_at,'updatedAt',u.updated_at),
         'shotCount',(SELECT count(*) FROM shots WHERE project_id=u.project_id AND unit_id=u.id),
         'candidateCount',(SELECT count(*) FROM project_asset_candidates WHERE project_id=u.project_id AND unit_id=u.id),
         'canvasCount',(SELECT count(DISTINCT l.canvas_id) FROM canvas_unit_links l JOIN canvas_projects c ON c.id=l.canvas_id
          AND c.project_id=l.project_id AND c.user_id=?2 WHERE l.project_id=u.project_id AND l.unit_id=u.id))
         FROM project_units u WHERE u.project_id=?1 ORDER BY u.position,u.created_at,u.id LIMIT 8")
         .bind(id).bind(user).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"metrics":metrics,"units":rows}))
}

async fn unit_counts(
    db: &mut SqliteConnection,
    user: &str,
    p: &str,
) -> Result<HashMap<String, i64>> {
    let rows:Vec<(String,i64)>=sqlx::query_as("SELECT l.unit_id,count(DISTINCT l.canvas_id)
        FROM canvas_unit_links l JOIN canvas_projects c ON c.id=l.canvas_id AND c.project_id=l.project_id
        WHERE c.user_id=? AND l.project_id=? GROUP BY l.unit_id").bind(user).bind(p).fetch_all(db).await?;
    Ok(rows.into_iter().collect())
}

pub async fn unit_summaries(pool: &SqlitePool, user: &str, p: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    context::owned(&mut tx, user, p).await?;
    let units = units::units_in(&mut tx, user, p, false).await?;
    let counts = unit_counts(&mut tx, user, p).await?;
    tx.commit().await?;
    Ok(json!({"units":units,"canvasCounts":counts}))
}

async fn canvases(
    db: &mut SqliteConnection,
    user: &str,
    p: &str,
    page: i64,
    size: i64,
) -> Result<Value> {
    let offset = (page - 1).saturating_mul(size.max(0));
    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM canvas_projects WHERE user_id=? AND project_id=?")
            .bind(user)
            .bind(p)
            .fetch_one(&mut *db)
            .await?;
    let rows:Vec<Json<Value>>=sqlx::query_scalar("SELECT json_object('id',id,'projectId',project_id,'title',coalesce(title,''),
            'revision',revision,'createdAt',created_at,'updatedAt',updated_at)
        FROM canvas_projects WHERE user_id=? AND project_id=? ORDER BY updated_at DESC,id LIMIT ? OFFSET ?")
        .bind(user).bind(p).bind(size).bind(offset).fetch_all(&mut *db).await?;
    let ids = rows.iter().map(|v| v.0["id"].clone()).collect::<Vec<_>>();
    let links:Vec<Json<Value>>=sqlx::query_scalar("SELECT json_object('id',l.id,'projectId',l.project_id,'canvasId',l.canvas_id,
        'unitId',l.unit_id,'role',l.role,'createdAt',l.created_at) FROM canvas_unit_links l
        JOIN project_units u ON u.id=l.unit_id AND u.project_id=l.project_id
        WHERE l.project_id=? AND l.canvas_id IN (SELECT value FROM json_each(?)) ORDER BY l.created_at,l.id")
        .bind(p).bind(json!(ids).to_string()).fetch_all(&mut *db).await?;
    Ok(
        json!({"canvases":rows,"canvasUnitLinks":links,"page":page,"pageSize":size,"total":total,
        "hasMore":size>0&&page.saturating_mul(size)<total}),
    )
}

pub async fn project_canvases(
    pool: &SqlitePool,
    user: &str,
    p: &str,
    page: i64,
    size: i64,
) -> Result<Value> {
    let mut tx = pool.begin().await?;
    context::owned(&mut tx, user, p).await?;
    let result = canvases(&mut tx, user, p, page, size).await?;
    tx.commit().await?;
    Ok(result)
}

fn broken() -> DbError {
    DbError::Conflict("项目制作记录不完整，请检查原始引用".into())
}

async fn attach_versions(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    view: &mut Value,
    chapter: bool,
) -> Result<()> {
    let assets = view["assets"]
        .as_array()
        .ok_or_else(broken)?
        .iter()
        .map(|v| (v["id"].as_str().unwrap_or("").to_string(), v.clone()))
        .collect::<HashMap<_, _>>();
    let mut used = HashSet::new();
    let mut versions: HashMap<String, Value> = HashMap::new();
    let refs = view["shotReferences"].as_array_mut().ok_or_else(broken)?;
    for entry in refs {
        let version = entry["assetVersionId"]
            .as_str()
            .ok_or_else(broken)?
            .to_owned();
        if !versions.contains_key(&version) {
            let asset:String=sqlx::query_scalar("SELECT v.asset_id FROM asset_versions v JOIN assets a ON a.id=v.asset_id
                JOIN project_asset_links l ON l.asset_id=a.id WHERE a.user_id=? AND l.project_id=? AND v.id=?")
                .bind(user).bind(project).bind(&version).fetch_optional(&mut *db).await?.ok_or_else(broken)?;
            let row = assets::referenced_version_in(db, user, project, &asset, &version).await?;
            versions.insert(version.clone(), row);
        }
        let row = &versions[&version];
        let id = row["assetId"].as_str().ok_or_else(broken)?;
        entry["asset"] = assets.get(id).ok_or_else(broken)?.clone();
        entry["referencedVersion"] = row.clone();
        used.insert(id.to_string());
    }
    if chapter {
        view["assets"]
            .as_array_mut()
            .ok_or_else(broken)?
            .retain(|a| a["id"].as_str().is_some_and(|id| used.contains(id)));
    }
    Ok(())
}

pub async fn production_detail(
    pool: &SqlitePool,
    user: &str,
    p: &str,
    chapter: Option<&str>,
) -> Result<(Value, Vec<TaskRow>)> {
    let mut tx = pool.begin().await?;
    let (workflows, tasks) = workflows::read_in(&mut tx, user, p, chapter).await?;
    let project = context::owned(&mut tx, user, p).await?;
    let mut view = assets::detail_in(&mut tx, user, p).await?;
    let mut shots = shots::read_in(&mut tx, user, p, chapter).await?;
    for k in ["shots", "shotRevisions", "shotArtifacts", "shotReferences"] {
        view[k] = shots[k].take();
    }
    view["workflows"] = workflows;
    attach_versions(&mut tx, user, p, &mut view, chapter.is_some()).await?;
    if let Some(unit) = chapter {
        view["unit"] = json!(units::unit_in(&mut tx, user, p, unit).await?);
        view["assetCandidates"]
            .as_array_mut()
            .ok_or_else(broken)?
            .retain(|c| {
                c["unitId"]
                    .as_str()
                    .is_none_or(|id| id.is_empty() || id == unit)
            });
        view.as_object_mut()
            .ok_or_else(broken)?
            .remove("assetFolders");
    } else {
        let mut page = canvases(&mut tx, user, p, 1, -1).await?;
        view["project"] = json!(project);
        view["units"] = json!(units::units_in(&mut tx, user, p, false).await?);
        view["unitCanvasCounts"] = json!(unit_counts(&mut tx, user, p).await?);
        view["canvases"] = page["canvases"].take();
        view["canvasUnitLinks"] = page["canvasUnitLinks"].take();
    }
    tx.commit().await?;
    Ok((view, tasks))
}
