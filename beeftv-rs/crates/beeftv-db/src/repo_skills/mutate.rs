use super::{library::detail_in, *};
use serde_json::Value;
use sqlx::Row;

#[derive(Default)]
pub struct Metadata {
    pub name: String,
    pub description: String,
    pub tag: String,
    pub private: bool,
    pub markdown_url: String,
    pub media: Vec<Media>,
    pub extra: String,
}
#[derive(Default)]
pub struct Source {
    pub kind: String,
    pub url: String,
    pub reference: String,
    pub subdir: String,
    pub commit: String,
    pub auto_update: bool,
}

async fn apply_meta(c: &mut SqliteConnection, user: &str, skill: &str, m: &Metadata) -> Result<()> {
    if m.name.trim().is_empty()
        || m.name.chars().count() > 80
        || m.description.trim().is_empty()
        || m.description.chars().count() > 1024
        || !CATEGORIES.iter().any(|v| v.0 == m.tag)
    {
        return Err(invalid());
    }
    let media = serde_json::to_string(&m.media).map_err(|_| invalid())?;
    let result=sqlx::query("UPDATE skills SET name=?,description=?,tag=?,is_private=?,markdown_url=?,showcase_media_json=?,extra_info=?,updated_at=?
        WHERE id=? AND owner_id=? AND status=1").bind(&m.name).bind(&m.description).bind(&m.tag)
        .bind(m.private).bind(&m.markdown_url).bind(media).bind(&m.extra).bind(now()).bind(skill).bind(user).execute(c).await?;
    if result.rows_affected() != 1 {
        return Err(Error::missing());
    }
    Ok(())
}

pub(super) async fn activate(
    c: &mut SqliteConnection,
    user: &str,
    pending: &Pending,
    src: &Source,
    release: Option<&Value>,
) -> Result<()> {
    let pin = &pending.pin;
    let at = now();
    pending.record(c).await?;
    sqlx::query(
        "UPDATE skill_versions SET source_commit=?,market_release_json=? WHERE skill_id=? AND id=?",
    )
    .bind(&src.commit)
    .bind(release.map(Value::to_string).unwrap_or_default())
    .bind(&pin.skill_id)
    .bind(&pin.version_id)
    .execute(&mut *c)
    .await?;
    let changed=sqlx::query("UPDATE skills SET source_type=?,source_url=?,source_ref=?,source_subdir=?,source_commit=?,auto_update=?,
        sync_status='synced',sync_error='',last_checked_at=?,last_synced_at=?,updated_at=? WHERE id=? AND owner_id=? AND status=1")
        .bind(&src.kind).bind(&src.url).bind(&src.reference).bind(&src.subdir).bind(&src.commit).bind(src.auto_update)
        .bind(&at).bind(&at).bind(&at).bind(&pin.skill_id).bind(user).execute(&mut *c).await?;
    if changed.rows_affected() != 1 {
        return Err(Error::missing());
    }
    install_state(c, user, &pin.skill_id, &pin.version_id, src.auto_update).await
}

pub async fn install(
    db: &Database,
    user: &str,
    meta: Metadata,
    source: Source,
    label: &str,
    files: Files,
) -> Result<Value> {
    require_user(user)?;
    if !matches!(source.kind.as_str(), "markdown" | "zip" | "github") || label.trim().is_empty() {
        return Err(invalid());
    }
    let key = id();
    let pending = Pending::stage(db, &key, label, files).await?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let at = now();
    sqlx::query(
        "INSERT INTO skills(id,owner_id,status,source,created_at,updated_at) VALUES(?,?,1,1,?,?)",
    )
    .bind(&key)
    .bind(user)
    .bind(&at)
    .bind(&at)
    .execute(&mut *tx)
    .await?;
    apply_meta(&mut tx, user, &key, &meta).await?;
    activate(&mut tx, user, &pending, &source, None).await?;
    let view = detail_in(&mut tx, user, &key, true).await?;
    commit(tx, vec![pending]).await?;
    Ok(view)
}

pub async fn edit(
    db: &Database,
    user: &str,
    skill: &str,
    meta: Metadata,
    markdown: Option<(String, String)>,
) -> Result<Value> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let current = detail_in(&mut tx, user, skill, true).await?;
    let mut staged = None;
    if matches!(
        current["sourceType"].as_str(),
        Some("markdown" | "builtin" | "local" | "")
    ) {
        let (entry, version) = markdown.ok_or_else(invalid)?;
        let mut files = if current["versionId"] == "" {
            Files::new()
        } else {
            package::library(
                &mut tx,
                db.data_dir(),
                &Pin::parse(&current)?,
                package::Capture::All,
            )
            .await?
            .contents
        };
        files.insert("SKILL.md".into(), entry.into_bytes());
        let source = Source {
            kind: "markdown".into(),
            url: meta.markdown_url.clone(),
            ..Default::default()
        };
        let pending = Pending::stage(db, skill, &version, files).await?;
        activate(
            &mut tx,
            user,
            &pending,
            &source,
            current.get("marketRelease"),
        )
        .await?;
        staged = Some(pending);
    }
    apply_meta(&mut tx, user, skill, &meta).await?;
    let view = detail_in(&mut tx, user, skill, true).await?;
    commit(tx, staged.into_iter().collect()).await?;
    Ok(view)
}

pub async fn rollback(db: &Database, user: &str, skill: &str, version: &str) -> Result<Value> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let current = detail_in(&mut tx, user, skill, true).await?;
    let row=sqlx::query("SELECT content_hash,coalesce(market_release_json,'') metadata FROM skill_versions WHERE id=? AND skill_id=?")
        .bind(version).bind(skill).fetch_optional(&mut *tx).await?
        .ok_or_else(||Error::bad("invalid_skill_version","指定版本不属于此技能"))?;
    let pin = Pin {
        skill_id: skill.into(),
        version_id: version.into(),
        content_hash: row.try_get("content_hash")?,
        ..Default::default()
    };
    let verified =
        package::library(&mut tx, db.data_dir(), &pin, package::Capture::Manifest).await?;
    let release =
        library::release(row.try_get("metadata")?)?.filter(|_| current["sourceType"] == "market");
    let field = |key: &str| release.as_ref().and_then(|r| r[key].as_str());
    // 只有市场发布快照带有原始显示信息。一般版本保留用户最近一次改名。
    let changed=sqlx::query("UPDATE skills AS s SET current_version_id=v.id,content_hash=v.content_hash,version_label=v.version_label,
        file_count=v.file_count,total_bytes=v.total_bytes,source_commit=v.source_commit,instruction=?,
        name=coalesce(?,s.name),description=coalesce(?,s.description),source_url=coalesce(?4,s.source_url),
        markdown_url=coalesce(?4,s.markdown_url),updated_at=?5 FROM skill_versions v
        WHERE s.id=?6 AND s.owner_id=?7 AND v.id=?8 AND v.skill_id=s.id")
        .bind(&verified.entry).bind(field("name")).bind(field("description")).bind(field("sourceUrl"))
        .bind(now()).bind(skill).bind(user).bind(version).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(Error::missing());
    }
    install_state(&mut tx, user, skill, version, current["autoUpdate"] == true).await?;
    sqlx::query("UPDATE user_skill_states SET added=1 WHERE user_id=? AND skill_id=?")
        .bind(user)
        .bind(skill)
        .execute(&mut *tx)
        .await?;
    let view = detail_in(&mut tx, user, skill, true).await?;
    tx.commit().await?;
    Ok(view)
}

pub async fn delete(db: &Database, user: &str, skill: &str) -> Result<()> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    detail_in(&mut tx, user, skill, true).await?;
    let versions: Vec<String> =
        sqlx::query_scalar("SELECT id FROM skill_versions WHERE skill_id=?")
            .bind(skill)
            .fetch_all(&mut *tx)
            .await?;
    let mut archives = Vec::new();
    for version in versions {
        // 只清理清单记录的文件，不根据用户输入或旧 package_key 递归删除目录。
        let path = package::archive_path(db.data_dir(), skill, &version, true)?;
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => archives.push(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(package::mismatch()),
        }
    }
    package::revoke(&mut tx, None, skill).await?;
    for sql in [
        "DELETE FROM user_skill_states WHERE skill_id=?",
        "DELETE FROM skill_files WHERE skill_version_id IN (SELECT id FROM skill_versions WHERE skill_id=?)",
        "DELETE FROM skill_versions WHERE skill_id=?",
        "DELETE FROM skills WHERE id=?",
    ] {
        sqlx::query(sql).bind(skill).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for archive in &archives {
        std::fs::remove_file(archive).map_err(|_| stored())?;
    }
    if let Some(parent) = archives.first().and_then(|p| p.parent()) {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

pub async fn auto_updates(db: &Database, user: &str) -> Result<Vec<String>> {
    require_user(user)?;
    Ok(sqlx::query_scalar("SELECT id FROM skills WHERE owner_id=? AND source_type='github' AND status=1 AND auto_update=1 ORDER BY id")
        .bind(user).fetch_all(db.pool()).await?)
}

pub struct Sync {
    pub skill: String,
    pub url: String,
    pub reference: String,
    pub subdir: String,
    pub commit: String,
    updated: String,
    current: String,
    auto_update: bool,
    owner: String,
}
pub async fn sync_target(db: &Database, user: &str, skill: &str) -> Result<Sync> {
    let mut c = db.pool().acquire().await?;
    let item = detail_in(&mut c, user, skill, true).await?;
    if item["sourceType"] != "github" {
        return Err(Error::bad("not_github_skill", "只有 GitHub 技能可以同步"));
    }
    let field = |name: &str| item[name].as_str().unwrap_or_default().to_owned();
    Ok(Sync {
        skill: skill.into(),
        owner: user.into(),
        url: field("sourceUrl"),
        reference: field("sourceRef"),
        subdir: field("sourceSubdir"),
        commit: field("sourceCommit"),
        updated: field("updatedAt"),
        current: field("versionId"),
        auto_update: item["autoUpdate"] == true,
    })
}

pub struct Update {
    pub name: String,
    pub description: String,
    pub version: String,
    pub commit: String,
    pub files: Files,
}

pub async fn sync_result(db: &Database, target: &Sync, result: Result<Update>) -> Result<Value> {
    let mut staged = None;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let check = detail_in(&mut tx, &target.owner, &target.skill, true).await?;
    if check["sourceType"] != "github"
        || check["versionId"] != target.current
        || check["updatedAt"] != target.updated
        || check["sourceCommit"] != target.commit
        || check["sourceUrl"] != target.url
        || check["sourceRef"] != target.reference
        || check["sourceSubdir"] != target.subdir
    {
        return Err(Error::conflict("skill_changed", "技能已更改，请重新同步"));
    }
    let result = match result {
        Ok(next) if next.commit == target.commit => {
            let pin = Pin {
                skill_id: target.skill.clone(),
                version_id: target.current.clone(),
                content_hash: check["contentHash"].as_str().unwrap_or_default().to_owned(),
                ..Default::default()
            };
            match package::library(&mut tx, db.data_dir(), &pin, package::Capture::Manifest).await {
                Ok(_) => Ok(None),
                Err(e) if e.status >= 500 => return Err(e),
                Err(_) => Ok(Some(next)),
            }
        }
        result => result.map(Some),
    };
    if let Ok(Some(next)) = result {
        let src = Source {
            kind: "github".into(),
            url: target.url.clone(),
            reference: target.reference.clone(),
            subdir: target.subdir.clone(),
            commit: next.commit,
            auto_update: target.auto_update,
        };
        let pending = Pending::stage(db, &target.skill, &next.version, next.files).await?;
        if src.commit == target.commit && check["contentHash"] != pending.pin.content_hash {
            return Err(package::mismatch());
        }
        activate(&mut tx, &target.owner, &pending, &src, None).await?;
        if src.commit != target.commit {
            sqlx::query("UPDATE skills SET name=?,description=? WHERE id=? AND owner_id=?")
                .bind(next.name)
                .bind(next.description)
                .bind(&target.skill)
                .bind(&target.owner)
                .execute(&mut *tx)
                .await?;
        }
        staged = Some(pending);
    } else {
        let (status, message) = match result {
            Ok(_) => ("synced", ""),
            Err(e) => ("failed", e.message),
        };
        let at = now();
        sqlx::query("UPDATE skills SET sync_status=?,sync_error=?,last_checked_at=?,updated_at=? WHERE id=? AND owner_id=?")
            .bind(status).bind(message).bind(&at).bind(&at).bind(&target.skill).bind(&target.owner).execute(&mut *tx).await?;
    }
    let view = detail_in(&mut tx, &target.owner, &target.skill, true).await?;
    commit(tx, staged.into_iter().collect()).await?;
    Ok(view)
}
