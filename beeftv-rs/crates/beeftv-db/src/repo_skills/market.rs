//! 云端版本身份与本机可编辑副本分离。远端更新只能命中相同市场、账号、技能三者绑定的记录。
use super::{library::detail_in, mutate::activate, *};
use serde_json::Value;

async fn save(
    db: &Database,
    user: &str,
    meta: Metadata,
    source: Source,
    payload: (Files, String, Option<Value>),
    endpoint: Option<&str>,
) -> Result<Value> {
    require_user(user)?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let (files, label, release) = payload;
    let at = now();
    let mut key = None;
    if let Some(endpoint) = endpoint {
        let existing:Option<(String,String,String,String,String)>=sqlx::query_as(
            "SELECT s.id,s.current_version_id,s.content_hash,coalesce(s.source_commit,''),coalesce(o.endpoint_hash,'')
             FROM skills s LEFT JOIN rs_skill_market_origins o ON o.user_id=s.owner_id AND o.skill_id=s.id
             WHERE s.owner_id=? AND s.source_type='market' AND s.source_ref=? AND s.status=1")
            .bind(user).bind(&source.reference).fetch_optional(&mut *tx).await?;
        if let Some((skill, version, hash, commit_id, bound)) = existing {
            if !bound.is_empty() && bound != endpoint {
                return Err(Error::conflict(
                    "market_origin_changed",
                    "该技能来自其他市场站点，原安装保持不变",
                ));
            }
            if source.commit == commit_id {
                if release
                    .as_ref()
                    .is_none_or(|release| release["contentHash"] != hash)
                {
                    return Err(package::mismatch());
                }
                let pin = Pin {
                    skill_id: skill.clone(),
                    version_id: version.clone(),
                    content_hash: hash,
                    ..Default::default()
                };
                match package::library(&mut tx, db.data_dir(), &pin, package::Capture::Manifest)
                    .await
                {
                    Ok(_) => {
                        install_state(&mut tx, user, &skill, &version, false).await?;
                        sqlx::query(
                            "UPDATE user_skill_states SET added=1 WHERE user_id=? AND skill_id=?",
                        )
                        .bind(user)
                        .bind(&skill)
                        .execute(&mut *tx)
                        .await?;
                        bind(&mut tx, user, &skill, endpoint).await?;
                        let out = detail_in(&mut tx, user, &skill, true).await?;
                        tx.commit().await?;
                        return Ok(out);
                    }
                    Err(e) if e.status >= 500 => return Err(e),
                    Err(_) => {}
                }
            }
            key = Some(skill);
        }
    }
    let skill = key.unwrap_or_else(id);
    let archive = Pending::stage(db, &skill, &label, files).await?;
    if source.kind == "market"
        && release
            .as_ref()
            .is_none_or(|r| r["contentHash"] != archive.pin.content_hash)
    {
        return Err(package::mismatch());
    }
    let result=sqlx::query("INSERT INTO skills(id,owner_id,name,description,source_type,source_ref,markdown_url,
        source,status,tag,is_private,showcase_media_json,created_at,updated_at)
        VALUES(?,?,?,?,?,?,?,1,1,?,1,'[]',?,?)
        ON CONFLICT(id) DO UPDATE SET name=excluded.name,description=excluded.description,markdown_url=excluded.markdown_url
        WHERE owner_id=excluded.owner_id AND source_type='market' AND excluded.source_type='market' AND source_ref=excluded.source_ref AND status=1")
        .bind(&skill).bind(user).bind(meta.name).bind(meta.description).bind(&source.kind).bind(&source.reference).bind(&source.url)
        .bind(meta.tag).bind(&at).bind(&at).execute(&mut *tx).await?;
    if result.rows_affected() != 1 {
        return Err(Error::conflict("skill_changed", "技能已更改，请重新安装"));
    }
    activate(&mut tx, user, &archive, &source, release.as_ref()).await?;
    if let Some(endpoint) = endpoint {
        bind(&mut tx, user, &skill, endpoint).await?;
        sqlx::query("UPDATE user_skill_states SET added=1 WHERE user_id=? AND skill_id=?")
            .bind(user)
            .bind(&skill)
            .execute(&mut *tx)
            .await?;
    }
    let out = detail_in(&mut tx, user, &skill, true).await?;
    commit(tx, vec![archive]).await?;
    Ok(out)
}

async fn bind(c: &mut SqliteConnection, user: &str, skill: &str, origin: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO rs_skill_market_origins(user_id,skill_id,endpoint_hash) VALUES(?,?,?)
        ON CONFLICT(user_id,skill_id) DO NOTHING",
    )
    .bind(user)
    .bind(skill)
    .bind(origin)
    .execute(c)
    .await?;
    Ok(())
}

pub async fn install_market(
    db: &Database,
    user: &str,
    release: Value,
    endpoint: &str,
    files: Files,
) -> Result<Value> {
    let field = |k: &str| -> Result<String> {
        Ok(release[k]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(invalid)?
            .trim()
            .into())
    };
    let meta = Metadata {
        name: field("name")?,
        description: field("description")?,
        tag: "others".into(),
        private: true,
        ..Default::default()
    };
    let label = field("versionLabel")?;
    let source = Source {
        kind: "market".into(),
        url: release["sourceUrl"].as_str().unwrap_or_default().into(),
        reference: field("skillId")?,
        commit: field("releaseId")?,
        ..Default::default()
    };
    save(
        db,
        user,
        meta,
        source,
        (files, label, Some(release)),
        Some(endpoint),
    )
    .await
}

pub async fn fork_market(db: &Database, user: &str, skill: &str) -> Result<Value> {
    let mut tx = db.pool().begin().await?;
    let mut current = detail_in(&mut tx, user, skill, false).await?;
    let data = package::library(
        &mut tx,
        db.data_dir(),
        &Pin::parse(&current)?,
        package::Capture::All,
    )
    .await?;
    tx.commit().await?;
    let meta = Metadata {
        name: format!(
            "{} · 我的改写",
            data.pin.skill_name.chars().take(72).collect::<String>()
        ),
        description: data.description,
        private: true,
        tag: current["tag"].as_str().unwrap_or("others").into(),
        ..Default::default()
    };
    let source = Source {
        kind: "markdown".into(),
        url: current["sourceUrl"].as_str().unwrap_or_default().into(),
        ..Default::default()
    };
    let release = current.get_mut("marketRelease").map(Value::take);
    save(
        db,
        user,
        meta,
        source,
        (data.contents, data.pin.version, release),
        None,
    )
    .await
}
