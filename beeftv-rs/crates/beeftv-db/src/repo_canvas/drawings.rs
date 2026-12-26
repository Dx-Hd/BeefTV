//! Personal drawings have independent revision numbers, scoped by both canvas and user.
use crate::{DbError, repo_team_projects};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool, sqlite::SqliteRow};

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct DrawingInput {
    drawing_id: String,
    engine: String,
    pub revision: Option<i64>,
    #[serde(default = "empty_object")]
    snapshot: Value,
    shape_count: i64,
    #[serde(rename = "pageCount")]
    _page_count: i64,
    preview_resource_id: String,
    render: Option<Render>,
}

fn empty_object() -> Value {
    json!({})
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Render {
    resource_id: String,
    page_id: String,
    width: i64,
    height: i64,
    mime_type: String,
    background: String,
    storage_key: String,
}

impl Render {
    fn normalized(&self) -> Result<Value, DbError> {
        let id = self.resource_id.trim();
        let key = self.storage_key.trim();
        let page = self.page_id.trim();
        if !matches!(self.background.trim(), "" | "white")
            || self.width < 0
            || self.height < 0
            || key
                .strip_prefix("resource:")
                .is_some_and(|stored| !id.is_empty() && id != stored)
        {
            return Err(DbError::Invalid("画板成品信息无效".into()));
        }
        if id.is_empty() && key.is_empty() && page.is_empty() {
            return Ok(Value::Null);
        }
        Ok(
            json!({"resourceId":id,"pageId":page,"width":self.width,"height":self.height,
         "mimeType":self.mime_type.trim(),"background":self.background.trim(),"storageKey":key}),
        )
    }
}

pub(super) async fn check_references(
    db: &mut SqliteConnection,
    user: &str,
    doc: &Value,
) -> Result<(), DbError> {
    repo_team_projects::drawings::check_resources(db, user, doc)
        .await
        .map_err(|err| match err {
            repo_team_projects::ProjectError::Sql(source) => DbError::Sqlx(source),
            _ => DbError::Invalid("引用的资源不存在或尚未就绪".into()),
        })?;
    let mut ids = std::collections::HashSet::new();
    crate::repo_assets::references(doc, "", &mut ids, true)?;
    if !ids.is_empty()
        && crate::repo_team_canvas::missing_resource(db, user, &json!(ids).to_string()).await?
    {
        return Err(DbError::Invalid("引用的资源不存在或尚未就绪".into()));
    }
    Ok(())
}

async fn owned_canvas(db: &mut SqliteConnection, user: &str, canvas: &str) -> Result<(), DbError> {
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE user_id=? AND id=?)")
            .bind(user)
            .bind(canvas)
            .fetch_one(db)
            .await?;
    if !owned {
        return Err(DbError::NotFound("画布不存在".into()));
    }
    Ok(())
}

const COLUMNS:&str="drawing_id,engine,revision,coalesce(shape_count,0) shapes,coalesce(page_count,1) pages,
    coalesce(preview_resource_id,'') preview,coalesce(render_resource_id,'') resource,
    coalesce(render_page_id,'') page,coalesce(render_width,0) width,coalesce(render_height,0) height,
    coalesce(render_mime_type,'') mime,coalesce(render_background,'') background,coalesce(render_storage_key,'') storage,
    CAST(created_at AS TEXT) created,CAST(updated_at AS TEXT) updated";

fn view(row: &SqliteRow, full: bool) -> Result<Value, DbError> {
    let text = |key: &str| row.try_get::<String, _>(key);
    let number = |key: &str| row.try_get::<i64, _>(key);
    let mut value = json!({"drawingId":text("drawing_id")?,"engine":text("engine")?,"revision":number("revision")?,
        "shapeCount":number("shapes")?,"pageCount":number("pages")?,"createdAt":text("created")?,"updatedAt":text("updated")?});
    let preview = text("preview")?;
    if !preview.is_empty() {
        value["previewResourceId"] = json!(preview)
    }
    let resource = text("resource")?;
    let page = text("page")?;
    let storage = text("storage")?;
    if !resource.is_empty() || !page.is_empty() || !storage.is_empty() {
        value["render"] = json!({"resourceId":resource,"pageId":page,"storageKey":storage,"width":number("width")?,
          "height":number("height")?,"mimeType":text("mime")?,"background":text("background")?});
    }
    if full {
        value["snapshot"] = serde_json::from_str(row.try_get::<&str, _>("snapshot_json")?)
            .map_err(|_| DbError::Invalid("画板快照损坏".into()))?;
    }
    Ok(value)
}

pub async fn list(pool: &SqlitePool, user: &str, canvas: &str) -> Result<Vec<Value>, DbError> {
    let mut tx = pool.begin().await?;
    owned_canvas(&mut tx, user, canvas).await?;
    let rows=sqlx::query(&format!("SELECT {COLUMNS} FROM canvas_drawings WHERE user_id=? AND canvas_id=? AND deleted_at IS NULL ORDER BY updated_at DESC,drawing_id"))
        .bind(user).bind(canvas).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    rows.iter().map(|row| view(row, false)).collect()
}

async fn fetch(
    db: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    id: &str,
) -> Result<Option<SqliteRow>, DbError> {
    Ok(sqlx::query(&format!(
        "SELECT {COLUMNS},snapshot_json,deleted_at IS NOT NULL deleted FROM canvas_drawings
        WHERE user_id=? AND canvas_id=? AND drawing_id=?"
    ))
    .bind(user)
    .bind(canvas)
    .bind(id)
    .fetch_optional(db)
    .await?)
}

pub async fn get(pool: &SqlitePool, user: &str, canvas: &str, id: &str) -> Result<Value, DbError> {
    let mut tx = pool.begin().await?;
    owned_canvas(&mut tx, user, canvas).await?;
    let row = fetch(&mut tx, user, canvas, id)
        .await?
        .ok_or_else(|| DbError::NotFound("画板不存在".into()))?;
    if row.try_get::<bool, _>("deleted")? {
        return Err(DbError::NotFound("画板不存在".into()));
    }
    tx.commit().await?;
    view(&row, true)
}

/// A deleted drawing always returns None, including retries of the original create request.
pub async fn put(
    pool: &SqlitePool,
    user: &str,
    canvas: &str,
    id: &str,
    d: DrawingInput,
) -> Result<Option<Value>, DbError> {
    if id.is_empty()
        || id.chars().count() > 80
        || (!d.drawing_id.is_empty() && d.drawing_id.trim() != id)
        || !matches!(d.engine.trim(), "" | "excalidraw")
        || d.shape_count < 0
    {
        return Err(DbError::Invalid("画板标识、引擎或图形数量无效".into()));
    }
    let revision = d
        .revision
        .filter(|n| (0..9_007_199_254_740_991).contains(n))
        .ok_or_else(|| DbError::Invalid("画板版本无效".into()))?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    owned_canvas(&mut tx, user, canvas).await?;
    let previous = if let Some(row) = fetch(&mut tx, user, canvas, id).await? {
        if row.try_get::<bool, _>("deleted")? {
            return Ok(None);
        }
        view(&row, true)?
    } else {
        Value::Null
    };
    let current = previous["revision"].as_i64().unwrap_or(0);
    let preview = d.preview_resource_id.trim();
    let render = match d.render {
        Some(render) => render.normalized()?,
        None => previous["render"].clone(),
    };
    check_references(
        &mut tx,
        user,
        &json!({"previewResourceId":preview,"render":render}),
    )
    .await?;
    check_references(&mut tx, user, &d.snapshot).await?;
    if current != revision {
        if revision + 1 == current
            && previous["engine"] == "excalidraw"
            && previous["snapshot"] == d.snapshot
            && previous["shapeCount"] == d.shape_count
            && previous["pageCount"] == 1
            && previous["previewResourceId"].as_str().unwrap_or("") == preview
            && previous["render"] == render
        {
            return Ok(Some(previous));
        }
        return Err(DbError::RevisionConflict {
            expected: revision,
            actual: current,
        });
    }
    let stamp = Utc::now().to_rfc3339();
    let written=sqlx::query(
        "INSERT INTO canvas_drawings (user_id,canvas_id,drawing_id,engine,revision,snapshot_json,shape_count,page_count,
          preview_resource_id,render_resource_id,render_page_id,render_width,render_height,render_mime_type,
          render_background,render_storage_key,created_at,updated_at)
         VALUES(?,?,?,'excalidraw',?,?,?,1,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(user_id,canvas_id,drawing_id) DO UPDATE SET
          engine=excluded.engine,revision=excluded.revision,snapshot_json=excluded.snapshot_json,shape_count=excluded.shape_count,
          page_count=excluded.page_count,preview_resource_id=excluded.preview_resource_id,render_resource_id=excluded.render_resource_id,
          render_page_id=excluded.render_page_id,render_width=excluded.render_width,render_height=excluded.render_height,
          render_mime_type=excluded.render_mime_type,render_background=excluded.render_background,
          render_storage_key=excluded.render_storage_key,updated_at=excluded.updated_at
         WHERE canvas_drawings.revision=? AND canvas_drawings.deleted_at IS NULL"
    ).bind(user).bind(canvas).bind(id).bind(revision+1).bind(d.snapshot.to_string()).bind(d.shape_count)
     .bind(preview).bind(render["resourceId"].as_str().unwrap_or("")).bind(render["pageId"].as_str().unwrap_or(""))
     .bind(render["width"].as_i64().unwrap_or(0)).bind(render["height"].as_i64().unwrap_or(0))
     .bind(render["mimeType"].as_str().unwrap_or("")).bind(render["background"].as_str().unwrap_or(""))
     .bind(render["storageKey"].as_str().unwrap_or("")).bind(&stamp).bind(&stamp).bind(revision)
     .execute(&mut *tx).await?;
    if written.rows_affected() != 1 {
        return Err(DbError::Conflict("画板版本已变化".into()));
    }
    let row = fetch(&mut tx, user, canvas, id)
        .await?
        .ok_or_else(|| DbError::NotFound("画板不存在".into()))?;
    let saved = view(&row, true)?;
    tx.commit().await?;
    Ok(Some(saved))
}

pub(crate) async fn tombstone(
    db: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    id: Option<&str>,
) -> Result<(), DbError> {
    let now = Utc::now().to_rfc3339();
    let res=sqlx::query("UPDATE canvas_drawings SET snapshot_json='{}',shape_count=0,page_count=1,
            preview_resource_id='',render_resource_id='',render_page_id='',render_width=0,render_height=0,
            render_mime_type='',render_background='',render_storage_key='',deleted_at=?1,updated_at=?1
            WHERE user_id=?2 AND canvas_id=?3 AND (?4 IS NULL OR drawing_id=?4) AND deleted_at IS NULL")
        .bind(now).bind(user).bind(canvas).bind(id).execute(&mut *db).await?;
    if res.rows_affected() == 0
        && let Some(id) = id
        && fetch(db, user, canvas, id).await?.is_none()
    {
        return Err(DbError::NotFound("画板不存在".into()));
    }
    Ok(())
}

pub async fn delete(pool: &SqlitePool, user: &str, canvas: &str, id: &str) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    owned_canvas(&mut tx, user, canvas).await?;
    tombstone(&mut tx, user, canvas, Some(id)).await?;
    tx.commit().await?;
    Ok(())
}
