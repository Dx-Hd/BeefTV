use super::*;
use sha2::{Digest, Sha256};

pub fn generated_entity_id(namespace: &str, task: &str) -> String {
    let sum = Sha256::digest(format!("{}:{}", namespace.trim(), task.trim()));
    hex::encode(&sum[..16])
}

pub(super) async fn position(
    db: &mut SqliteConnection,
    project: &str,
    folder: &str,
) -> Result<i64> {
    if !folder.is_empty()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM project_asset_folders WHERE id=? AND project_id=?)",
        )
        .bind(folder)
        .bind(project)
        .fetch_one(&mut *db)
        .await?
    {
        return Err(invalid("文件夹不属于当前项目"));
    }
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(MAX(position),-1)+1 FROM project_asset_links
        WHERE project_id=? AND COALESCE(folder_id,'')=?",
    )
    .bind(project)
    .bind(folder)
    .fetch_one(db)
    .await?)
}

async fn attach(
    db: &mut SqliteConnection,
    project: &str,
    asset: &str,
    folder: &str,
) -> Result<bool> {
    let pos = position(db, project, folder).await?;
    let result = sqlx::query(
        "INSERT INTO project_asset_links(id,project_id,asset_id,folder_id,position,created_at)
       VALUES(?,?,?,?,?,?) ON CONFLICT(project_id,asset_id) DO NOTHING",
    )
    .bind(uid())
    .bind(project)
    .bind(asset)
    .bind(folder)
    .bind(pos)
    .bind(stamp())
    .execute(db)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub(super) async fn create_record(
    db: &mut SqliteConnection,
    user: &str,
    doc: &Value,
) -> Result<()> {
    let now = stamp();
    sqlx::query("INSERT INTO assets(id,user_id,kind,category,status,title,primary_version_id,payload_json,created_at,updated_at)
        VALUES(?,?,?,?,'confirmed',?,?,?,?,?)")
        .bind(string(doc,"id")?).bind(user).bind(string(doc,"kind")?).bind(string(doc,"category")?)
        .bind(string(doc,"title")?).bind(string(doc,"primaryVersionId")?).bind(doc.to_string())
        .bind(&now).bind(&now).execute(db).await?;
    Ok(())
}

async fn resource_data(db: &mut SqliteConnection, user: &str, id: &str) -> Result<Value> {
    let data:JsonValue=sqlx::query_scalar(
        "SELECT json_object('storageKey','resource:'||id,'mimeType',mime_type,'kind',kind,'mediaType',kind,
            'size',COALESCE(size,0),'width',COALESCE(width,0),'height',COALESCE(height,0),
            'durationMs',COALESCE(duration_ms,0),'status',status)
         FROM resources WHERE user_id=? AND id=? AND status='ready' AND COALESCE(kind,'')<>''")
        .bind(user).bind(id).fetch_optional(db).await?.ok_or_else(missing)?;
    Ok(data.0)
}

pub(super) async fn insert_confirmed(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    doc: &Value,
    definition: &str,
    prompt: &str,
    note: &str,
) -> Result<()> {
    create_record(db, user, doc).await?;
    let now = stamp();
    let asset = string(doc, "id")?;
    sqlx::query("INSERT INTO asset_versions(id,asset_id,version,status,definition_json,prompt,note,created_at,updated_at)
        VALUES(?,?,1,'confirmed',?,?,?,?,?)").bind(string(doc,"primaryVersionId")?).bind(asset)
        .bind(definition).bind(prompt).bind(note).bind(&now).bind(&now).execute(&mut *db).await?;
    attach(db, project, asset, "").await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn ensure_generated_project_asset(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    task: &str,
    shot: &str,
    resource: &str,
    kind: &str,
    prompt: &str,
) -> Result<String> {
    context::active(db, user, project).await?;
    if task.trim().is_empty() || !matches!(kind, "image" | "video" | "audio") {
        return Err(invalid("生成任务或媒体类型无效"));
    }
    let mut data = resource_data(db, user, resource).await?;
    if data["kind"] != kind {
        return Err(invalid("生成资源与任务媒体类型不符"));
    }
    let title:String=sqlx::query_scalar("SELECT COALESCE(NULLIF(trim(s.title),''),'镜头产物')
        FROM shots s JOIN tasks t ON t.id=? AND t.user_id=? AND (t.project_id=s.project_id OR EXISTS(
            SELECT 1 FROM canvas_projects cp WHERE cp.id=t.project_id AND cp.user_id=t.user_id AND cp.project_id=s.project_id))
        WHERE s.project_id=? AND s.id=?")
        .bind(task).bind(user).bind(project).bind(shot).fetch_optional(&mut *db).await?.ok_or_else(missing)?;
    let version = generated_entity_id("version", task);
    let asset = generated_entity_id("asset", task);
    let existing:Option<(String,String,String)>=sqlx::query_as(
        "SELECT v.id,COALESCE(json_extract(a.payload_json,'$.data.storageKey'),''),COALESCE(json_extract(a.payload_json,'$.metadata.shotId'),'')
        FROM asset_versions v JOIN assets a ON v.asset_id=a.id JOIN project_asset_links l ON a.id=l.asset_id
        LEFT JOIN asset_representations r ON r.asset_version_id=v.id AND r.role='output'
        WHERE l.project_id=? AND a.user_id=? AND ((r.task_id=? AND r.resource_id=?) OR (a.id=? AND v.id=?)) LIMIT 1")
        .bind(project).bind(user).bind(task).bind(resource).bind(&asset).bind(&version).fetch_optional(&mut *db).await?;
    if let Some((found, key, old_shot)) = existing {
        if key != format!("resource:{resource}") || (!old_shot.is_empty() && old_shot != shot) {
            return Err(conflict("生成任务已登记其他资源或镜头"));
        }
        return Ok(found);
    }
    let label = match kind {
        "video" => "视频",
        "audio" => "音频",
        _ => "图片",
    };
    let path = format!("/api/resources/{resource}/file");
    data[if kind == "image" { "dataUrl" } else { "url" }] = json!(path);
    data["bytes"] = data["size"].take();
    for key in ["width", "height"] {
        data[key] = json!(data[key].as_i64().unwrap_or_default().max(1));
    }
    let now = stamp();
    let doc = json!({"id":asset,"kind":kind,"category":"material","status":"confirmed","primaryVersionId":version,
        "title":format!("{title} · {label}"),"coverUrl":path,"tags":[],"createdAt":now,"updatedAt":now,
        "data":data,"metadata":{"source":"short-drama-workflow","taskId":task,"shotId":shot,"projectIds":[project]}});
    insert_confirmed(db, user, project, &doc, "{}", prompt, "工作流生成产物").await?;
    context::touch(db, user, project).await?;
    Ok(version)
}

pub(super) async fn link_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    req: &Value,
) -> Result<(String, bool)> {
    let id = string(req, "assetId")?;
    if id.is_empty() {
        return Err(invalid("请选择素材或已上传的资源"));
    }
    let folder = string(req, "folderId")?;
    let selected = string(req, "category")?;
    if !selected.is_empty() {
        category(selected)?;
    }
    let exists = sqlx::query_scalar::<_, String>("SELECT user_id FROM assets WHERE id=?")
        .bind(id)
        .fetch_optional(&mut *db)
        .await?;
    if exists.as_ref().is_some_and(|owner| owner != user) {
        return Err(missing());
    }
    if exists.is_none() {
        let mut data = resource_data(db, user, id).await?;
        data["source"] = json!(if string(req, "source")? == "canvas" {
            "canvas"
        } else {
            "uploaded"
        });
        let kind = string(&data, "kind")?;
        let source = if matches!(kind, "image" | "video" | "audio" | "model") {
            "material"
        } else {
            "other"
        };
        let title = match string(req, "title")? {
            "" => {
                let mut name = format!("未命名{kind}");
                if data["width"].as_i64().unwrap_or(0) > 0
                    && data["height"].as_i64().unwrap_or(0) > 0
                {
                    name.push_str(&format!(" {}x{}", data["width"], data["height"]));
                }
                name
            }
            name => name.to_owned(),
        };
        let now = stamp();
        create_record(db,user,&json!({"id":id,"kind":kind,"title":title,"tags":[],"data":data,
            "category":if selected.is_empty(){source}else{selected},"status":"confirmed","createdAt":now,"updatedAt":now})).await?;
    }
    if !attach(db, project, id, folder).await? {
        return Ok((id.to_owned(), false));
    }
    let now = stamp();
    let mut first: Option<String> = sqlx::query_scalar(
        "SELECT id FROM asset_versions WHERE asset_id=? ORDER BY version DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    if first.is_none() {
        let v = uid();
        sqlx::query("INSERT INTO asset_versions(id,asset_id,version,status,definition_json,created_at,updated_at)
            SELECT ?,id,1,COALESCE(NULLIF(status,''),'confirmed'),'{}',?,? FROM assets WHERE id=? AND user_id=?")
            .bind(&v).bind(&now).bind(&now).bind(id).bind(user).execute(&mut *db).await?;
        first = Some(v);
    }
    sqlx::query("UPDATE assets SET category=COALESCE(NULLIF(?,''),NULLIF(category,''),'other'),
        status=COALESCE(NULLIF(status,''),'confirmed'),primary_version_id=COALESCE(NULLIF(primary_version_id,''),?),updated_at=?
        WHERE id=? AND user_id=?").bind(selected).bind(first).bind(now).bind(id).bind(user).execute(db).await?;
    Ok((id.to_owned(), true))
}

pub async fn link(pool: &SqlitePool, user: &str, project: &str, req: Value) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let (asset, created) = link_in(&mut tx, user, project, &req).await?;
    if created {
        context::touch(&mut tx, user, project).await?;
    }
    let row = summary_in(&mut tx, user, project, &asset).await?;
    tx.commit().await?;
    Ok(json!({"asset":row}))
}

async fn check_unlink(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    asset: &str,
) -> Result<()> {
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM shot_asset_references r JOIN shots s ON s.id=r.shot_id
        JOIN asset_versions v ON v.id=r.asset_version_id WHERE s.project_id=? AND v.asset_id=?)",
    )
    .bind(project)
    .bind(asset)
    .fetch_one(&mut *db)
    .await?;
    if used {
        return Err(conflict("素材仍被项目镜头引用，不能移除"));
    }
    let card:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM canvas_projects c WHERE c.user_id=? AND c.project_id=?
        AND CASE WHEN json_valid(c.payload_json) THEN EXISTS(SELECT 1 FROM json_each(c.payload_json,'$.nodes') node
            WHERE json_extract(node.value,'$.metadata.characterAssetId')=?) ELSE 1 END)")
        .bind(user).bind(project).bind(asset).fetch_one(db).await?;
    if card {
        return Err(conflict("素材仍被项目画布引用或画布无法核对"));
    }
    Ok(())
}

pub async fn mutate_asset(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    asset: &str,
    req: Option<Value>,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let current = summary_in(&mut tx, user, project, asset).await?;
    let result = if let Some(body) = req {
        match (body.get("category"), body.get("folderId")) {
            (Some(_), None) => {
                let cat = category(string(&body, "category")?)?;
                if current["category"] == "character" && cat != "character" {
                    check_unlink(&mut tx, user, project, asset).await?;
                }
                sqlx::query("UPDATE assets SET category=?,updated_at=? WHERE id=? AND user_id=?")
                    .bind(cat)
                    .bind(stamp())
                    .bind(asset)
                    .bind(user)
                    .execute(&mut *tx)
                    .await?;
            }
            (None, Some(Value::String(folder))) => {
                let pos = position(&mut tx, project, folder.trim()).await?;
                sqlx::query("UPDATE project_asset_links SET folder_id=?,position=? WHERE project_id=? AND asset_id=?")
                    .bind(folder.trim()).bind(pos).bind(project).bind(asset).execute(&mut *tx).await?;
            }
            _ => return Err(invalid("一次只能修改素材分类或所在文件夹")),
        }
        json!({"asset":summary_in(&mut tx,user,project,asset).await?})
    } else {
        check_unlink(&mut tx, user, project, asset).await?;
        sqlx::query("DELETE FROM project_asset_links WHERE project_id=? AND asset_id=?")
            .bind(project)
            .bind(asset)
            .execute(&mut *tx)
            .await?;
        json!({"id":asset})
    };
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn version(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    asset: &str,
    body: Value,
) -> Result<Value> {
    let raw = string(&body, "definitionJson")?;
    let def = if raw.is_empty() { "{}" } else { raw };
    let parsed =
        serde_json::from_str::<Value>(def).map_err(|_| invalid("素材版本设定必须是有效 JSON"))?;
    let prompt = string(&body, "prompt")?;
    let note = string(&body, "note")?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let current = summary_in(&mut tx, user, project, asset).await?;
    if current["category"] == "character" && !parsed.is_object() {
        return Err(invalid("角色设定必须为对象"));
    }
    let version = uid();
    let now = stamp();
    let number:i64=sqlx::query_scalar("INSERT INTO asset_versions(id,asset_id,version,status,definition_json,prompt,note,created_at,updated_at)
        SELECT ?,?,COALESCE(MAX(version),0)+1,'draft',?,?,?,?,? FROM asset_versions WHERE asset_id=? RETURNING version")
        .bind(&version).bind(asset).bind(def).bind(prompt).bind(note).bind(&now).bind(&now).bind(asset).fetch_one(&mut *tx).await?;
    sqlx::query("UPDATE assets SET primary_version_id=?,status='draft',updated_at=? WHERE id=? AND user_id=?")
        .bind(&version).bind(&now).bind(asset).bind(user).execute(&mut *tx).await?;
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(
        json!({"version":{"id":version,"assetId":asset,"version":number,"status":"draft","definitionJson":def,
        "prompt":prompt,"note":note,"createdAt":now,"updatedAt":now}}),
    )
}
