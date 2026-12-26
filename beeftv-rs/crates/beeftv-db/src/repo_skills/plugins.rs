use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub struct Plugin {
    pub plugin_id: String,
    pub author: String,
    pub slug: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub files: Files,
}

fn slug(s: &str) -> String {
    let clean = s
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let clean = clean.trim_matches(['-', '_']);
    if clean.is_empty() {
        "skill".into()
    } else {
        clean.into()
    }
}

async fn identity(c: &mut SqliteConnection, user: &str, p: &Plugin, url: &str) -> Result<String> {
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM skills WHERE owner_id=? AND
        source_type='plugin' AND source_url=? AND source_subdir=? LIMIT 1",
    )
    .bind(user)
    .bind(url)
    .bind(&p.slug)
    .fetch_optional(&mut *c)
    .await?
    {
        return Ok(existing);
    }
    let key = format!("plugin-{}-{}", slug(&p.plugin_id), slug(&p.slug));
    if key.len() <= 80
        && !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM skills WHERE id=?)")
            .bind(&key)
            .fetch_one(&mut *c)
            .await?
    {
        return Ok(key);
    }
    // 不同插件 ID 或目录名可能被短名规则折叠为同一字符串，不能认领已有的另一来源。
    let digest = Sha256::digest(format!("{user}\0{url}\0{}", p.slug));
    Ok(format!("plugin-{}", hex::encode(digest)))
}

pub async fn sync_plugins(db: &Database, user: &str, plugins: Vec<Plugin>) -> Result<()> {
    require_user(user)?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let existing: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM skills WHERE owner_id=? AND source_type='plugin' AND status=1",
    )
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    let at = now();
    for package in plugins {
        if package.plugin_id.trim().is_empty() || package.slug.trim().is_empty() {
            return Err(invalid());
        }
        let url = format!("plugin://{}", package.plugin_id);
        let key = identity(&mut tx, user, &package, &url).await?;
        if !seen.insert(key.clone()) {
            return Err(Error::conflict(
                "duplicate_plugin_skill",
                "同一插件中出现重复技能目录",
            ));
        }
        let changed=sqlx::query("INSERT INTO skills(id,owner_id,name,description,author_name,source_type,source_url,source_ref,source_subdir,
            sync_status,auto_update,last_checked_at,last_synced_at,status,source,tag,is_private,showcase_media_json,created_at,updated_at)
            VALUES(?,?,?,?,?,'plugin',?,?,?,'synced',0,?,?,1,3,'others',0,'[]',?,?)
            ON CONFLICT(id) DO UPDATE SET status=1,name=excluded.name,description=excluded.description,
                author_name=excluded.author_name,source_ref=excluded.source_ref,last_checked_at=excluded.last_checked_at
            WHERE owner_id=excluded.owner_id AND source_type='plugin' AND source_url=excluded.source_url AND source_subdir=excluded.source_subdir")
            .bind(&key).bind(user).bind(&package.name).bind(&package.description).bind(&package.author)
            .bind(&url).bind(&package.version).bind(&package.slug).bind(&at).bind(&at).bind(&at).bind(&at)
            .execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::denied("技能来源冲突"));
        }
        let (version,hash,label):(String,String,String)=sqlx::query_as("SELECT coalesce(current_version_id,''),coalesce(content_hash,''),coalesce(version_label,'') FROM skills WHERE id=?")
            .bind(&key).fetch_one(&mut *tx).await?;
        let active = if !version.is_empty()
            && label == package.version
            && publication::manifest(&package.files)?.1 == hash
            && package::library(
                &mut tx,
                db.data_dir(),
                &Pin {
                    skill_id: key.clone(),
                    version_id: version.clone(),
                    content_hash: hash,
                    ..Default::default()
                },
                package::Capture::Manifest,
            )
            .await
            .is_ok()
        {
            version
        } else {
            let archive = Pending::stage(db, &key, &package.version, package.files).await?;
            archive.record(&mut tx).await?;
            sqlx::query("UPDATE skills SET last_synced_at=?,updated_at=? WHERE id=?")
                .bind(&at)
                .bind(&at)
                .bind(&key)
                .execute(&mut *tx)
                .await?;
            let version = archive.pin.version_id.clone();
            pending.push(archive);
            version
        };
        install_state(&mut tx, user, &key, &active, false).await?;
    }
    // 暂停时保留停用选择和历史版本。status=0 同时切断列表、助手持有和脚本授权。
    for key in existing {
        if !seen.contains(&key) {
            package::revoke(&mut tx, None, &key).await?;
            sqlx::query("UPDATE skills SET status=0,updated_at=? WHERE owner_id=? AND id=? AND source_type='plugin'")
                .bind(&at).bind(user).bind(key).execute(&mut *tx).await?;
        }
    }
    commit(tx, pending).await?;
    Ok(())
}
