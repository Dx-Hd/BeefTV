//! 保存本机私人草稿和待确认的投稿快照。准备步骤不上传文件或使用远端身份。
use super::*;
use package::{File, MAX_PACKAGE, MAX_TEXT};
use std::collections::{BTreeMap, HashSet};

fn invalid() -> Error {
    Error::bad("invalid_skill_package", "技能名称、说明或包内容无效")
}

async fn check_canvas(c: &mut SqliteConnection, user: &str, canvas: &str) -> Result<()> {
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE user_id=? AND id=?)")
            .bind(user)
            .bind(canvas)
            .fetch_one(c)
            .await?;
    if !found || canvas.trim().is_empty() || user.trim().is_empty() {
        return Err(Error::missing());
    }
    Ok(())
}

pub fn manifest(files: &BTreeMap<String, Vec<u8>>) -> Result<(Vec<File>, String, i64)> {
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut result = Vec::new();
    let mut names = HashSet::new();
    if !files.contains_key("SKILL.md") {
        return Err(invalid());
    }
    for (path, body) in files {
        total += body.len() as u64;
        if !package::valid_path(path) || !names.insert(path.to_lowercase()) || total > MAX_PACKAGE {
            return Err(invalid());
        }
        hash.update(path.as_bytes());
        hash.update([0]);
        hash.update(body);
        hash.update([0]);
        let kind = if path == "SKILL.md" {
            "entry"
        } else if package::script(path) {
            "script"
        } else {
            "reference"
        };
        let mime = match path
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "md" => "text/markdown",
            "js" | "mjs" | "cjs" => "text/javascript",
            "json" => "application/json",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            _ if std::str::from_utf8(body).is_ok() => "text/plain",
            _ => "application/octet-stream",
        };
        result.push(File {
            path: path.clone(),
            kind: kind.into(),
            mime_type: mime.into(),
            size: body.len() as i64,
            sha256: digest(body),
        });
    }
    Ok((result, hex::encode(hash.finalize()), total as i64))
}

pub async fn insert_version(
    c: &mut SqliteConnection,
    pin: &Pin,
    files: &[File],
    total: i64,
) -> Result<()> {
    let at = now();
    sqlx::query("INSERT INTO skill_versions(id,skill_id,version_label,content_hash,entry_path,package_key,file_count,total_bytes,source_commit,market_release_json,created_at)
        VALUES(?,?,?,?,'SKILL.md',?,?,?,'','',?)")
        .bind(&pin.version_id).bind(&pin.skill_id).bind(&pin.version).bind(&pin.content_hash)
        .bind(format!("{}/{}.zip",pin.skill_id,pin.version_id)).bind(files.len() as i64).bind(total).bind(&at).execute(&mut *c).await?;
    for item in files {
        sqlx::query("INSERT INTO skill_files(id,skill_version_id,path,kind,mime_type,size,sha256,created_at) VALUES(?,?,?,?,?,?,?,?)")
            .bind(uid()).bind(&pin.version_id).bind(&item.path).bind(&item.kind).bind(&item.mime_type).bind(item.size).bind(&item.sha256)
            .bind(&at).execute(&mut *c).await?;
    }
    Ok(())
}

pub async fn create(
    db: &Database,
    user: &str,
    canvas: Option<&str>,
    name: &str,
    description: &str,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<Value> {
    let name = name.trim();
    let description = description.trim();
    if name.is_empty()
        || name.chars().count() > 80
        || description.is_empty()
        || description.chars().count() > 1024
        || user.trim().is_empty()
    {
        return Err(invalid());
    }
    let entry = std::str::from_utf8(files.get("SKILL.md").ok_or_else(invalid)?)
        .map_err(|_| invalid())?
        .to_owned();
    if entry.trim().is_empty() || entry.len() > MAX_TEXT {
        return Err(invalid());
    }
    let (manifest, hash, total) = manifest(&files)?;
    let pin = Pin {
        skill_id: uid(),
        version_id: uid(),
        content_hash: hash,
        skill_name: name.to_owned(),
        version: "1.0.0".into(),
    };
    let at = now();
    let source = if files.len() == 1 { "markdown" } else { "zip" };
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    if let Some(canvas) = canvas {
        check_canvas(&mut tx, user, canvas).await?;
    }
    sqlx::query("INSERT INTO skills(id,owner_id,name,description,instruction,current_version_id,version_label,content_hash,file_count,total_bytes,
        source_type,status,source,is_private,tag,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,1,0,1,'others',?,?)")
        .bind(&pin.skill_id).bind(user).bind(name).bind(description).bind(&entry).bind(&pin.version_id)
        .bind(&pin.version).bind(&pin.content_hash).bind(manifest.len() as i64).bind(total).bind(source).bind(&at).bind(&at)
        .execute(&mut *tx).await?;
    insert_version(&mut tx, &pin, &manifest, total).await?;
    sqlx::query("INSERT INTO user_skill_states(id,user_id,skill_id,installed_version_id,auto_update,added,liked,created_at,updated_at)
        VALUES(?,?,?,?,0,1,0,?,?)").bind(uid()).bind(user).bind(&pin.skill_id).bind(&pin.version_id).bind(&at).bind(&at)
        .execute(&mut *tx).await?;
    let draft = pin.clone();
    let dir = db.data_dir().to_owned();
    let path = tokio::task::spawn_blocking(move || package::write_archive(&dir, &draft, &files))
        .await
        .map_err(|_| Error::stored())??;
    if let Err(e) = tx.commit().await {
        let _ = std::fs::remove_file(path);
        return Err(e.into());
    }
    Ok(
        json!({"skillId":pin.skill_id,"skillName":name,"description":description,"instruction":entry,"versionId":pin.version_id,
        "version":pin.version,"contentHash":pin.content_hash,"fileCount":manifest.len(),"totalBytes":total,"sourceType":source,
        "status":1,"isPrivate":true,"isAdded":true,"isOwner":true,"tag":"others","createdAt":at,"updatedAt":at}),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preview {
    canvas_id: String,
    skill_id: String,
    publication_target: String,
    #[serde(default)]
    market_skill_id: String,
    metadata: Value,
}

pub async fn prepare(db: &Database, user: &str, args: Preview) -> Result<Value> {
    let Preview {
        canvas_id,
        skill_id,
        publication_target,
        market_skill_id,
        mut metadata,
    } = args;
    if !match publication_target.as_str() {
        "new" => market_skill_id.is_empty(),
        "existing" => valid_id(&market_skill_id) && market_skill_id != skill_id,
        _ => false,
    } || metadata.get("skillId").is_some()
    {
        return Err(Error::bad(
            "invalid_publication_target",
            "请明确指定新技能或已有市场技能编号",
        ));
    }
    let req = metadata["requirements"].as_array().ok_or_else(invalid)?;
    if !metadata["license"]
        .as_str()
        .is_some_and(|v| !v.trim().is_empty() && v.len() < 160)
        || req.iter().any(|r| {
            !matches!(
                r.as_str(),
                Some("beeftv.canvas" | "model.image" | "model.audio" | "model.video")
            )
        })
        || metadata.to_string().len() > 32768
    {
        return Err(Error::bad(
            "invalid_publication_metadata",
            "请检查投稿许可证及能力要求",
        ));
    }
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    check_canvas(&mut tx, user, &canvas_id).await?;
    let (version_id, content_hash): (String, String) = sqlx::query_as(
        "SELECT current_version_id,content_hash FROM skills WHERE id=? AND owner_id=? AND status=1",
    )
    .bind(&skill_id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(Error::missing)?;
    let pin = Pin {
        skill_id,
        version_id,
        content_hash,
        ..Default::default()
    };
    let data = package::resolve(&mut tx, db.data_dir(), user, &pin, "", true).await?;
    if !market_skill_id.is_empty() {
        metadata["skillId"] = json!(market_skill_id);
    }
    for (key, value) in [
        ("name", data.pin.skill_name),
        ("description", data.description),
        ("versionLabel", data.pin.version),
    ] {
        if metadata[key].as_str().is_none_or(|s| s.trim().is_empty()) {
            metadata[key] = json!(value);
        }
    }
    let plan_id = uid();
    let at = now();
    let plan = json!({"planId":plan_id,"canvasId":canvas_id,"skillId":pin.skill_id,"versionId":pin.version_id,"contentHash":pin.content_hash,
        "publicationTarget":publication_target,"marketSkillId":market_skill_id,"instruction":data.entry,"archiveSha256":data.archive_hash,
        "metadata":metadata,"files":data.files,"status":"awaiting_upload_confirmation","createdAt":at});
    sqlx::query("INSERT INTO rs_skill_publish_plans(user_id,canvas_id,plan_id,payload,created_at) VALUES(?,?,?,?,?)")
        .bind(user).bind(canvas_id).bind(plan_id).bind(plan.to_string()).bind(at).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"plan":plan,"actionRequired":"user_upload_confirmation"}))
}

pub async fn status(db: &Database, user: &str, canvas: &str, plan_id: &str) -> Result<Value> {
    let body:String=sqlx::query_scalar("SELECT p.payload FROM rs_skill_publish_plans p JOIN canvas_projects c ON c.id=p.canvas_id AND c.user_id=p.user_id
        WHERE p.user_id=? AND p.canvas_id=? AND p.plan_id=?")
        .bind(user).bind(canvas).bind(plan_id).fetch_optional(db.pool()).await?.ok_or_else(Error::missing)?;
    serde_json::from_str(&body).map_err(|_| Error::stored())
}
