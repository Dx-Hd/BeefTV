use super::{ProjectError, Result, media, valid_id};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const INVALID: ProjectError = ProjectError::Invalid("绘图标识、快照或版本无效");

pub async fn check_resources(
    db: &mut SqliteConnection,
    team: &str,
    document: &Value,
) -> Result<()> {
    fn collect<'a>(node: &'a Value, ids: &mut HashSet<&'a str>) {
        match node {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if let Some(s) = value.as_str() {
                        if key == "resourceId" || key.ends_with("ResourceId") {
                            if !s.is_empty() {
                                ids.insert(s);
                            }
                        } else if key == "storageKey" || key.ends_with("StorageKey") {
                            if let Some(id) = s.strip_prefix("resource:") {
                                ids.insert(id);
                            }
                        } else if let Some(id) = s
                            .strip_prefix("/api/team/resources/")
                            .and_then(|x| x.strip_suffix("/file"))
                        {
                            ids.insert(id);
                        }
                    } else {
                        collect(value, ids);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|value| collect(value, ids)),
            _ => {}
        }
    }
    let mut ids = HashSet::new();
    collect(document, &mut ids);
    if !ids.is_empty()
        && crate::repo_team_canvas::missing_resource(db, team, &json!(ids).to_string()).await?
    {
        return Err(ProjectError::Conflict("画布引用的团队素材不存在或尚未保存"));
    }
    Ok(())
}

async fn fetch(db: &mut SqliteConnection, team: &str, canvas: &str, id: &str) -> Result<Value> {
    let row = sqlx::query(
        "SELECT d.engine,d.revision,d.snapshot_json,d.shape_count,d.page_count,
         COALESCE(d.preview_resource_id,'') preview,COALESCE(d.render_resource_id,'') render_id,
         d.render_page_id,d.render_width,d.render_height,d.render_mime_type,d.render_background,
         CAST(d.created_at AS TEXT) created,CAST(d.updated_at AS TEXT) updated
         FROM canvas_drawings d JOIN canvas_projects c ON c.id=d.canvas_id AND c.user_id=d.user_id
         WHERE d.user_id=? AND d.canvas_id=? AND d.drawing_id=? AND d.deleted_at IS NULL",
    )
    .bind(team)
    .bind(canvas)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(ProjectError::NotFound)?;
    let s = |key: &str| row.try_get::<String, _>(key);
    let n = |key: &str| row.try_get::<i64, _>(key);
    let snap: Value = serde_json::from_str(&s("snapshot_json")?)?;
    let mut value = json!({"drawingId":id,"engine":s("engine")?,"revision":n("revision")?,"snapshot":snap,
        "shapeCount":n("shape_count")?,"pageCount":n("page_count")?,"createdAt":s("created")?,"updatedAt":s("updated")?});
    let preview = s("preview")?;
    if !preview.is_empty() {
        media(db, team, &preview, "image").await?;
        value["previewResourceId"] = json!(preview);
    }
    let render = s("render_id")?;
    if !render.is_empty() {
        media(db, team, &render, "image").await?;
        value["render"] = json!({"resourceId":render,"storageKey":format!("resource:{render}"),"pageId":s("render_page_id")?,
            "width":n("render_width")?,"height":n("render_height")?,"mimeType":s("render_mime_type")?,"background":s("render_background")?});
    }
    Ok(value)
}

pub async fn drawing(pool: &SqlitePool, team: &str, canvas: &str, id: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let result = fetch(&mut tx, team, canvas, id).await?;
    tx.commit().await?;
    Ok(result)
}

fn validate_snapshot(d: &Value) -> Result<()> {
    let snapshot = &d["snapshot"];
    if d["engine"] != "excalidraw"
        || d["pageCount"] != 1
        || !snapshot.is_object()
        || snapshot.get("files").is_some_and(|v| !v.is_object())
        || snapshot.get("elements").is_some_and(|v| !v.is_array())
    {
        return Err(INVALID);
    }
    let mut count = 0;
    for shape in snapshot["elements"].as_array().into_iter().flatten() {
        if !shape.is_object() {
            return Err(INVALID);
        }
        if shape["isDeleted"] == true {
            continue;
        }
        count += 1;
        if shape["type"] == "image" {
            let file = shape["fileId"].as_str().ok_or(INVALID)?;
            if matches!(shape["status"].as_str(), Some("pending" | "error"))
                || !snapshot["files"][file]["dataURL"]
                    .as_str()
                    .is_some_and(|v| v.starts_with("data:image/") && v.contains(','))
            {
                return Err(ProjectError::Invalid("绘图嵌入图片不可用"));
            }
        }
    }
    if d["shapeCount"] != count {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) async fn store(
    db: &mut SqliteConnection,
    team: &str,
    canvas: &str,
    id: &str,
    d: &Value,
) -> Result<Value> {
    if !valid_id(canvas) || !valid_id(id) || d["drawingId"] != id {
        return Err(INVALID);
    }
    let revision = d["revision"]
        .as_i64()
        .filter(|r| (0..9_007_199_254_740_991).contains(r))
        .ok_or(INVALID)?;
    validate_snapshot(d)?;
    check_resources(db, team, &d["snapshot"]).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE id=? AND user_id=?)")
            .bind(canvas)
            .bind(team)
            .fetch_one(&mut *db)
            .await?;
    if !exists {
        return Err(ProjectError::NotFound);
    }
    let prior: Option<(String, i64)> = sqlx::query_as(
        "SELECT canvas_id,revision FROM canvas_drawings WHERE user_id=? AND drawing_id=?",
    )
    .bind(team)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    if prior.as_ref().is_some_and(|(owner, _)| owner != canvas) {
        return Err(ProjectError::Conflict(
            "绘图版本已变化或属于其他画布，请保留草稿并重新核对",
        ));
    }
    let preview = d["previewResourceId"].as_str().unwrap_or("");
    if !preview.is_empty() {
        media(db, team, preview, "image").await?;
    }
    let previous = if prior.is_some() {
        fetch(db, team, canvas, id).await?
    } else {
        Value::Null
    };
    let render = if d["render"].is_null() {
        &previous["render"]
    } else {
        &d["render"]
    };
    let resource = render["resourceId"].as_str().unwrap_or("");
    let page = render["pageId"].as_str().unwrap_or("");
    let width = render["width"].as_i64().unwrap_or(0);
    let height = render["height"].as_i64().unwrap_or(0);
    let key = if render.is_null() {
        String::new()
    } else {
        format!("resource:{resource}")
    };
    if !render.is_null() {
        if resource.is_empty()
            || page.is_empty()
            || width < 1
            || height < 1
            || render["background"] != "white"
            || render["mimeType"] != "image/png"
            || render["storageKey"]
                .as_str()
                .is_some_and(|v| !v.is_empty() && v != key)
        {
            return Err(ProjectError::Invalid("绘图生成图参数无效"));
        }
        media(db, team, resource, "image").await?;
    }
    let current = prior.map_or(0, |(_, n)| n);
    if current != revision {
        if current == revision + 1
            && previous["snapshot"] == d["snapshot"]
            && previous["engine"] == d["engine"]
            && previous["shapeCount"] == d["shapeCount"]
            && previous["pageCount"] == d["pageCount"]
            && previous["previewResourceId"].as_str().unwrap_or("") == preview
            && [
                "resourceId",
                "pageId",
                "width",
                "height",
                "mimeType",
                "background",
            ]
            .iter()
            .all(|k| previous["render"][*k] == render[*k])
        {
            return Ok(previous);
        }
        return Err(ProjectError::Conflict(
            "绘图已更新，请保留草稿并加载最新版本",
        ));
    }
    let stamp = Utc::now().to_rfc3339();
    let written=sqlx::query(
        "INSERT INTO canvas_drawings(user_id,canvas_id,drawing_id,engine,revision,snapshot_json,shape_count,page_count,
          preview_resource_id,render_resource_id,render_page_id,render_width,render_height,render_mime_type,
          render_background,render_storage_key,created_at,updated_at)
         VALUES(?,?,?,'excalidraw',?,?,?,1,?,?,?,?,?,'image/png','white',?,?,?)
         ON CONFLICT(user_id,canvas_id,drawing_id) DO UPDATE SET
          revision=excluded.revision,snapshot_json=excluded.snapshot_json,shape_count=excluded.shape_count,
          preview_resource_id=excluded.preview_resource_id,render_resource_id=excluded.render_resource_id,
          render_page_id=excluded.render_page_id,render_width=excluded.render_width,render_height=excluded.render_height,
          render_mime_type=excluded.render_mime_type,render_background=excluded.render_background,
          render_storage_key=excluded.render_storage_key,updated_at=excluded.updated_at
         WHERE canvas_drawings.revision=? AND canvas_drawings.deleted_at IS NULL",
    ).bind(team).bind(canvas).bind(id).bind(revision+1).bind(d["snapshot"].to_string()).bind(d["shapeCount"].as_i64())
        .bind(preview).bind(resource).bind(page).bind(width).bind(height).bind(key).bind(&stamp).bind(&stamp)
        .bind(revision).execute(&mut *db).await?;
    if written.rows_affected() != 1 {
        return Err(ProjectError::Conflict("绘图已删除或版本过期"));
    }
    fetch(db, team, canvas, id).await
}

pub async fn save_drawing(
    pool: &SqlitePool,
    team: &str,
    canvas: &str,
    id: &str,
    d: &Value,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = store(&mut tx, team, canvas, id, d).await?;
    tx.commit().await?;
    Ok(result)
}

pub(super) async fn insert_canvas(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
    document: &Value,
) -> Result<()> {
    crate::repo_team_art::validate_nodes(None, &document["nodes"])
        .map_err(|_| ProjectError::Conflict("请清除美术批改报告后再复制或导入画布"))?;
    let title = document["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名画布");
    let stamp = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO canvas_projects(id,user_id,title,payload_json,revision,created_at,updated_at)
        VALUES(?,?,?,?,1,?,?)",
    )
    .bind(id)
    .bind(team)
    .bind(title)
    .bind(document.to_string())
    .bind(&stamp)
    .bind(&stamp)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) fn summary(metadata: &mut Value, drawing: &Value) {
    for (field, key) in [
        ("drawingId", "drawingId"),
        ("drawingEngine", "engine"),
        ("drawingRevision", "revision"),
        ("drawingShapeCount", "shapeCount"),
        ("drawingPageCount", "pageCount"),
        ("drawingUpdatedAt", "updatedAt"),
    ] {
        metadata[field] = drawing[key].clone();
    }
    if let Some(id) = drawing["previewResourceId"].as_str() {
        metadata["drawingPreviewStorageKey"] = json!(format!("resource:{id}"));
        metadata["drawingPreviewUrl"] = json!(format!("/api/team/resources/{id}/file"));
    }
}

pub(super) async fn finish_drawings(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
    document: &mut Value,
    stored: &HashMap<String, Value>,
) -> Result<()> {
    let mut used = HashSet::new();
    for node in document["nodes"].as_array_mut().ok_or(INVALID)? {
        if node["type"] != "drawing" {
            continue;
        }
        let meta = &mut node["metadata"];
        let source = meta["drawingId"].as_str().ok_or(INVALID)?.to_owned();
        let drawing = stored.get(&source).ok_or(INVALID)?;
        if !meta["drawingEngine"].is_null() && meta["drawingEngine"] != "excalidraw"
            || meta["drawingShapeCount"].as_i64().unwrap_or(0)
                != drawing["shapeCount"].as_i64().ok_or(INVALID)?
            || meta["drawingPageCount"].as_i64().unwrap_or(1) != 1
        {
            return Err(ProjectError::Conflict("绘图摘要与保存内容不一致"));
        }
        used.insert(source);
        summary(meta, drawing);
    }
    if used.len() != stored.len() {
        return Err(INVALID);
    }
    sqlx::query("UPDATE canvas_projects SET payload_json=? WHERE user_id=? AND id=?")
        .bind(document.to_string())
        .bind(team)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

async fn prior_copy(
    db: &mut SqliteConnection,
    team: &str,
    member: &str,
    op: &str,
    hash: Option<&str>,
) -> Result<Option<Value>> {
    let row:Option<(String,String)>=sqlx::query_as(
        "SELECT request_hash,result_json FROM team_canvas_copy_receipts WHERE team_id=? AND member_id=? AND operation_id=?",
    ).bind(team).bind(member).bind(op).fetch_optional(db).await?;
    if let Some((old, result)) = row {
        if hash.is_some_and(|s| s != old) {
            return Err(ProjectError::Conflict("复制编号已用于其他请求"));
        }
        return Ok(Some(serde_json::from_str(&result)?));
    }
    Ok(None)
}

pub async fn copy_status(pool: &SqlitePool, team: &str, member: &str, op: &str) -> Result<Value> {
    prior_copy(&mut *pool.acquire().await?, team, member, op, None)
        .await?
        .ok_or(ProjectError::NotFound)
}

pub(super) fn clear_runtime(doc: &mut Value) {
    match doc {
        Value::Array(arr) => arr.iter_mut().for_each(clear_runtime),
        Value::Object(obj) => {
            obj.retain(|key, _| {
                let field = key.to_ascii_lowercase();
                !field.ends_with("taskid")
                    && !field.starts_with("taskclientoperation")
                    && !matches!(
                        field.as_str(),
                        "task"
                            | "tasks"
                            | "taskstatus"
                            | "taskerror"
                            | "taskprogress"
                            | "operationid"
                            | "clientoperationid"
                            | "sessionid"
                            | "conversationid"
                            | "charge"
                            | "charges"
                            | "chargeid"
                            | "chargestatus"
                            | "billing"
                            | "payment"
                            | "reservation"
                            | "reservedpoints"
                            | "refund"
                            | "refundstatus"
                            | "remotecontenthash"
                            | "paymentstatus"
                            | "billingstatus"
                            | "pendingbackendsession"
                    )
            });
            obj.values_mut().for_each(clear_runtime);
        }
        _ => {}
    }
}

pub async fn copy_canvas(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    op: &str,
    raw: &[u8],
    req: Value,
) -> Result<Value> {
    let source = req["sourceCanvasId"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or(INVALID)?;
    let revision = req["sourceRevision"]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or(INVALID)?;
    let refs = req["drawings"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .ok_or(INVALID)?;
    let hash = hex::encode(Sha256::digest(raw));
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(result) = prior_copy(&mut tx, team, member, op, Some(&hash)).await? {
        tx.commit().await?;
        return Ok(result);
    }
    let (actual, title, data): (i64, String, String) = sqlx::query_as(
        "SELECT revision,title,payload_json FROM canvas_projects WHERE user_id=? AND id=?",
    )
    .bind(team)
    .bind(source)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ProjectError::NotFound)?;
    if actual != revision {
        return Err(ProjectError::SourceChanged);
    }
    let mut doc: Value = serde_json::from_str(&data)?;
    let id = format!("team-copy-{}", Uuid::new_v4());
    let fields = doc.as_object_mut().ok_or(INVALID)?;
    for key in [
        "id",
        "revision",
        "projectId",
        "folderId",
        "workspaceProjectId",
        "createdAt",
        "updatedAt",
        "viewport",
    ] {
        fields.remove(key);
    }
    doc["title"] = json!(format!("{} 副本", title.trim()));
    if let Some(name) = doc["canvasTitle"].as_str() {
        doc["canvasTitle"] = json!(format!("{name} 副本"));
    }
    doc["teamCanvasCopy"] = json!({"sourceId":source,"sourceRevision":revision,"id":id});
    check_resources(&mut tx, team, &doc).await?;
    super::copy::prepare(&mut doc)?;
    let nodes = doc["nodes"].as_array().ok_or(INVALID)?;
    let mut expected = HashMap::new();
    for node in nodes {
        if node["type"] == "drawing" {
            let metadata = &node["metadata"];
            let key = metadata["drawingId"].as_str().ok_or(INVALID)?;
            let version = metadata["drawingRevision"].as_i64().ok_or(INVALID)?;
            if expected.insert(key, version).is_some_and(|n| n != version) {
                return Err(ProjectError::SourceChanged);
            }
        }
    }
    if expected.len() != refs.len() {
        return Err(ProjectError::SourceChanged);
    }
    insert_canvas(&mut tx, team, &id, &doc).await?;
    let mut stored = HashMap::new();
    let mut receipts = Vec::new();
    for item in refs {
        let old = item["drawingId"].as_str().ok_or(INVALID)?;
        let requested = item["revision"].as_i64().ok_or(INVALID)?;
        if expected.remove(old) != Some(requested) {
            return Err(ProjectError::SourceChanged);
        }
        let mut d = fetch(&mut tx, team, source, old).await?;
        if d["revision"] != requested {
            return Err(ProjectError::SourceChanged);
        }
        let new_id = format!("drawing-{}", Uuid::new_v4());
        d["drawingId"] = json!(new_id);
        d["revision"] = json!(0);
        let saved = store(&mut tx, team, &id, &new_id, &d).await?;
        let snapshot_hash = hex::encode(Sha256::digest(saved["snapshot"].to_string().as_bytes()));
        receipts.push(json!({"sourceDrawingId":old,"sourceRevision":requested,"drawingId":new_id,"revision":1,"snapshotHash":snapshot_hash}));
        stored.insert(old.to_owned(), saved);
    }
    finish_drawings(&mut tx, team, &id, &mut doc, &stored).await?;
    let result = json!({"operationId":op,"requestHash":hash,"sourceCanvasId":source,"sourceRevision":revision,
        "canvasId":id,"canvasRevision":1,"drawings":receipts});
    sqlx::query("INSERT INTO team_canvas_copy_receipts
        (id,team_id,member_id,operation_id,request_hash,source_canvas_id,target_canvas_id,result_json,created_at)
        VALUES(?,?,?,?,?,?,?,?,?)").bind(Uuid::new_v4().to_string()).bind(team).bind(member).bind(op)
        .bind(hash).bind(source).bind(id).bind(result.to_string()).bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(result)
}
