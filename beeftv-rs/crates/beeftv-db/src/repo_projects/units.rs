use super::*;
use std::{collections::HashSet, sync::LazyLock};
fn unit_select(full: bool) -> String {
    let source = if full {
        "COALESCE(u.source_text, '')"
    } else {
        "''"
    };
    format!(
        "SELECT u.id, u.project_id, COALESCE(u.parent_id, '') AS parent_id, \
    COALESCE(u.kind, 'episode') AS kind, COALESCE(u.title, '') AS title, \
    {source} AS source_text, COALESCE(u.word_count, 0) AS word_count, \
    COALESCE(u.status, 'active') AS status, COALESCE(u.position, 0) AS position, \
    CAST(u.created_at AS TEXT) AS created_at, CAST(u.updated_at AS TEXT) AS updated_at \
    FROM project_units u INNER JOIN projects p ON p.id = u.project_id"
    )
}

pub async fn list_project_units(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
) -> Result<Vec<ProjectUnitRow>> {
    let mut db = pool.acquire().await?;
    units_in(&mut db, user_id, project_id, true).await
}

pub async fn get_project_unit(
    pool: &SqlitePool,
    user_id: &str,
    project_id: &str,
    unit_id: &str,
) -> Result<Option<ProjectUnitRow>> {
    let sql = format!(
        "{} WHERE u.id = ? AND u.project_id = ? AND p.user_id = ?",
        unit_select(true)
    );
    let row = sqlx::query_as::<_, ProjectUnitRow>(&sql)
        .bind(unit_id)
        .bind(project_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub(super) async fn units_in(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
    full: bool,
) -> Result<Vec<ProjectUnitRow>> {
    let projection = unit_select(full);
    Ok(sqlx::query_as(&format!(
        "{projection} WHERE p.user_id=? AND u.project_id=? ORDER BY u.position,u.created_at,u.id"
    ))
    .bind(user)
    .bind(id)
    .fetch_all(db)
    .await?)
}
pub(super) async fn unit_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: &str,
) -> Result<ProjectUnitRow> {
    sqlx::query_as(&format!(
        "{} WHERE p.user_id=? AND u.project_id=? AND u.id=?",
        unit_select(true)
    ))
    .bind(user)
    .bind(project)
    .bind(unit)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| DbError::NotFound("章节不存在".into()))
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateProjectUnitInput {
    pub parent_id: String,
    #[serde(alias = "unitType")]
    pub kind: String,
    pub title: String,
    pub source_text: String,
    #[serde(alias = "sortOrder")]
    pub position: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateProjectUnitInput {
    pub title: Option<String>,
    pub source_text: Option<String>,
    #[serde(alias = "sortOrder")]
    pub position: Option<i64>,
    pub status: Option<String>,
}

fn word_count(source: &str) -> i64 {
    static TAGS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("<[^>]+>").expect("valid HTML tag pattern"));
    let plain = TAGS.replace_all(source, "");
    html_escape::decode_html_entities(&plain)
        .trim()
        .chars()
        .count() as i64
}
fn make_unit(project: &str, input: CreateProjectUnitInput) -> Result<ProjectUnitRow> {
    let kind = nonempty(&input.kind, "chapter");
    let title = input.title.trim();
    if !matches!(kind.as_str(), "episode" | "chapter") || title.is_empty() {
        return Err(DbError::Invalid("请填写章节标题，并选择章节或分集".into()));
    }
    let now = now_rfc3339();
    Ok(ProjectUnitRow {
        id: Uuid::new_v4().to_string(),
        project_id: project.into(),
        parent_id: input.parent_id.trim().into(),
        title: title.into(),
        kind,
        position: input.position.max(0),
        word_count: word_count(&input.source_text),
        source_text: input.source_text,
        status: "draft".into(),
        created_at: now.clone(),
        updated_at: now,
    })
}

pub(super) async fn insert_unit(db: &mut SqliteConnection, row: &ProjectUnitRow) -> Result<()> {
    sqlx::query(
        "INSERT INTO project_units \
         (id, project_id, parent_id, kind, title, source_text, word_count, status, position, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.project_id)
    .bind(&row.parent_id)
    .bind(&row.kind)
    .bind(&row.title)
    .bind(&row.source_text)
    .bind(row.word_count)
    .bind(&row.status)
    .bind(row.position)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(db)
    .await?;

    Ok(())
}

pub async fn create_project_unit(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    input: CreateProjectUnitInput,
) -> Result<ProjectUnitRow> {
    let row = make_unit(project, input)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    if !row.parent_id.is_empty() {
        context::require_unit(&mut tx, project, &row.parent_id).await?
    }
    insert_unit(&mut tx, &row).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn import_project_units(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    input: Vec<CreateProjectUnitInput>,
) -> Result<Vec<ProjectUnitRow>> {
    if !(1..=2500).contains(&input.len()) {
        return Err(DbError::Invalid("一次导入 1 到 2500 章".into()));
    }
    let mut rows = input
        .into_iter()
        .map(|item| make_unit(project, item))
        .collect::<Result<Vec<_>>>()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(position)+1,0) FROM project_units WHERE project_id=?",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    for (i, row) in rows.iter_mut().enumerate() {
        if !row.parent_id.is_empty() {
            context::require_unit(&mut tx, project, &row.parent_id).await?
        }
        row.position = count
            .checked_add(i as i64)
            .ok_or_else(|| DbError::Invalid("章节位置超出范围".into()))?;
        insert_unit(&mut tx, row).await?;
        row.source_text.clear();
    }
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(rows)
}

pub async fn reorder_project_units(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    ids: &[String],
) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let existing =
        sqlx::query_scalar::<_, String>("SELECT id FROM project_units WHERE project_id=?")
            .bind(project)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
    if ids.len() != existing.len()
        || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        || ids.iter().any(|i| !existing.contains(i))
    {
        return Err(DbError::Invalid(
            "排序须包含当前项目的全部章节，且不能重复".into(),
        ));
    }
    let now = now_rfc3339();
    for (pos, id) in ids.iter().enumerate() {
        sqlx::query("UPDATE project_units SET position=?,updated_at=? WHERE project_id=? AND id=?")
            .bind(pos as i64)
            .bind(&now)
            .bind(project)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn update_project_unit(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    id: &str,
    input: UpdateProjectUnitInput,
) -> Result<ProjectUnitRow> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let mut row = unit_in(&mut tx, user, project, id).await?;
    if let Some(title) = input.title {
        if title.trim().is_empty() {
            return Err(DbError::Invalid("章节标题不能为空".into()));
        }
        row.title = title.trim().into();
    }
    if let Some(status) = input.status {
        if !matches!(status.as_str(), "draft" | "ready" | "completed") {
            return Err(DbError::Invalid("章节状态无效".into()));
        }
        row.status = status;
    }
    if let Some(pos) = input.position {
        row.position = pos.max(0)
    }
    let now = now_rfc3339();
    if let Some(source) = input.source_text
        && row.source_text != source
    {
        row.source_text = source;
        row.word_count = word_count(&row.source_text);
        sqlx::query("UPDATE shot_artifacts SET status='stale',selected=0,updated_at=? WHERE project_id=? AND unit_id=? AND status NOT IN ('failed','stale')")
            .bind(&now).bind(project).bind(id).execute(&mut *tx).await?;
        crate::repo_project_workflows::invalidate_unit(&mut tx, project, id, "story", &now).await?;
    }
    row.updated_at = now;
    sqlx::query("UPDATE project_units SET title=?,source_text=?,word_count=?,status=?,position=?,updated_at=? WHERE id=? AND project_id=?")
        .bind(&row.title).bind(&row.source_text).bind(row.word_count).bind(&row.status).bind(row.position)
        .bind(&row.updated_at).bind(id).bind(project).execute(&mut *tx).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn delete_project_unit(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    id: &str,
) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    context::require_unit(&mut tx, project, id).await?;
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=?1 AND status IN ('running','queued','held','text_replay')
        AND json_valid(input_json) AND (project_id=?2 OR input_json->>'$.metadata.domainProjectId'=?2)
        AND coalesce(input_json->>'$.metadata.chapterId', input_json->>'$.metadata.unitId')=?3)")
        .bind(user).bind(project).bind(id).fetch_one(&mut *tx).await?;
    if busy {
        return Err(DbError::Conflict("章节仍有任务在处理".into()));
    }
    remove_production(&mut tx, project, Some(id)).await?;
    sqlx::query("UPDATE project_units SET parent_id='' WHERE project_id=? AND parent_id=?")
        .bind(project)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM project_units WHERE id=? AND project_id=?")
        .bind(id)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(true)
}
