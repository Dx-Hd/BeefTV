use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, sqlite::SqliteRow};

pub const CATEGORIES: [(&str, &str); 5] = [
    ("drama", "短剧影视"),
    ("ecommerce", "电商营销"),
    ("creative", "创意设计"),
    ("social", "社媒内容"),
    ("others", "其他"),
];

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Query {
    pub page: i64,
    pub page_size: i64,
    pub search: String,
    pub sort: String,
    pub scope: String,
    pub tag: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(alias = "showcase_uri", default)]
    pub showcase_uri: String,
    #[serde(alias = "showcase_url")]
    pub showcase_url: String,
}

const SELECT:&str="SELECT s.id,s.name,s.description,s.current_version_id,s.version_label,s.content_hash,s.file_count,
 s.total_bytes,s.source_type,s.source_url,s.source_ref,s.source_subdir,s.source_commit,s.sync_status,s.sync_error,
 s.auto_update,CAST(s.last_checked_at AS TEXT) checked,CAST(s.last_synced_at AS TEXT) synced,s.status,s.markdown_url,
 CAST(s.created_at AS TEXT) created, CAST(s.updated_at AS TEXT) updated,s.source,s.tag,s.sort_weight,s.is_private,
 s.owner_id,s.author_name,s.author_avatar_url,s.showcase_media_json,s.extra_info,v.market_release_json,
 coalesce(s.initial_like_count,0)+(SELECT COUNT(*) FROM user_skill_states WHERE skill_id=s.id AND liked=1) likes,
 coalesce(s.initial_added_count,0)+(SELECT COUNT(*) FROM user_skill_states WHERE skill_id=s.id AND added=1) additions,
 coalesce(u.liked,0) liked,coalesce(u.added,0) added";
const VISIBLE:&str=" FROM skills s LEFT JOIN user_skill_states u ON u.user_id=?1 AND u.skill_id=s.id
 LEFT JOIN skill_versions v ON v.id=s.current_version_id AND v.skill_id=s.id
 WHERE s.status=1 AND (s.is_private=0 OR s.owner_id=?1 OR u.added=1 OR
 EXISTS(SELECT 1 FROM skill_versions held WHERE held.id=u.installed_version_id AND held.skill_id=s.id))";

pub(super) fn release(raw: &str) -> Result<Option<Value>> {
    match raw.trim() {
        "" | "null" => Ok(None),
        raw => serde_json::from_str(raw).map(Some).map_err(|_| stored()),
    }
}

fn item(row: SqliteRow, user: &str, detail: bool) -> Result<Value> {
    let text = |field: &str| -> Result<String> {
        Ok(row.try_get::<Option<String>, _>(field)?.unwrap_or_default())
    };
    let num = |field: &str| -> Result<i64> {
        Ok(row.try_get::<Option<i64>, _>(field)?.unwrap_or_default())
    };
    let owner = text("owner_id")?;
    let source = text("source_type")?;
    let market = release(&text("market_release_json")?)?;
    let mut name = text("author_name")?;
    if source == "market"
        && let Some(author) = market.as_ref().and_then(|v| v["author"].as_str())
    {
        name = author.to_owned();
    }
    let media: Vec<Media> = match text("showcase_media_json")?.trim() {
        "" | "null" => Vec::new(),
        raw => serde_json::from_str(raw).map_err(|_| stored())?,
    };
    let mut data = json!({
        "skillId":text("id")?, "skillName":text("name")?,"description":text("description")?,
        "versionId":text("current_version_id")?,"version":text("version_label")?,
        "contentHash":text("content_hash")?,"fileCount":num("file_count")?, "totalBytes":num("total_bytes")?,
        "sourceType":source,"sourceUrl":text("source_url")?,"sourceRef":text("source_ref")?,
        "sourceSubdir":text("source_subdir")?,"sourceCommit":text("source_commit")?,
        "syncStatus":text("sync_status")?,"syncError":text("sync_error")?,"autoUpdate":num("auto_update")?!=0,
        "status":num("status")?,"markdownUrl":text("markdown_url")?,"createdAt":text("created")?,
        "updatedAt":text("updated")?,"source":num("source")?,"tag":text("tag")?,
        "sortWeight":num("sort_weight")?,"isPrivate":num("is_private")?!=0,
        "likeCount":num("likes")?,"isLike":num("liked")?!=0,"ownerUid":owner,
        "effectiveUser":{"name":name,"avatarUrl":text("author_avatar_url")?,"uid":owner},
        "originalSkillId":null,"showcaseMedia":media,"addedCount":num("additions")?,
        "isTest":false,"extraInfo":text("extra_info")?,"isAdded":num("added")?!=0,"isOwner":owner==user
    });
    if detail {
        data["instruction"] = json!(text("instruction")?)
    }
    for (field, col) in [("lastCheckedAt", "checked"), ("lastSyncedAt", "synced")] {
        let time = text(col)?;
        if !time.is_empty() {
            data[field] = json!(time)
        }
    }
    if let Some(meta) = market {
        data["marketRelease"] = meta
    }
    Ok(data)
}

pub async fn list(db: &Database, user: &str, q: Query, added: bool) -> Result<Value> {
    require_user(user)?;
    let page = q.page.max(1);
    let size = if q.page_size <= 0 {
        20
    } else {
        q.page_size.min(80)
    };
    let offset = (page - 1).saturating_mul(size);
    let scope = if added {
        "u.added=1"
    } else {
        match q.scope.as_str() {
            "mine" => "(s.owner_id=?1 OR u.added=1 OR coalesce(u.installed_version_id,'')<>'')",
            "created" => "s.owner_id=?1",
            "favorites" => "u.liked=1 AND (s.owner_id=?1 OR s.is_private=0)",
            _ => "s.is_private=0",
        }
    };
    let tag = if CATEGORIES.iter().any(|item| item.0 == q.tag.trim()) {
        q.tag.trim()
    } else {
        ""
    };
    let order = match q.sort.as_str() {
        "new" => "s.created_at DESC",
        "updated" => "s.sort_weight DESC,s.updated_at DESC",
        _ => "additions DESC,s.updated_at DESC",
    };
    let from=format!("{VISIBLE} AND {scope} AND (?2='' OR s.tag=?2) AND (?3='' OR
        instr(lower(s.name),lower(?3))>0 OR instr(lower(s.description),lower(?3))>0 OR instr(lower(s.author_name),lower(?3))>0)");
    let mut tx = db.pool().begin().await?;
    let rows = sqlx::query(&format!(
        "{SELECT}{from} ORDER BY {order},s.id LIMIT ?4 OFFSET ?5"
    ))
    .bind(user)
    .bind(tag)
    .bind(q.search.trim())
    .bind(if added { -1 } else { size })
    .bind(offset)
    .fetch_all(&mut *tx)
    .await?;
    let skills = rows
        .into_iter()
        .map(|r| item(r, user, false))
        .collect::<Result<Vec<_>>>()?;
    if added {
        return Ok(json!({"skills":skills}));
    }
    let total: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*){from}"))
        .bind(user)
        .bind(tag)
        .bind(q.search.trim())
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let next = page.saturating_mul(size);
    Ok(
        json!({"skills":skills,"page":page,"pageSize":size,"hasMore":next<total,"totalCount":total,
        "nextOffset":if next<total{next}else{0},
        "categories":CATEGORIES.map(|(value,label)|json!({"value":value,"label":label}))}),
    )
}

pub(super) async fn detail_in(
    c: &mut SqliteConnection,
    user: &str,
    skill: &str,
    owner: bool,
) -> Result<Value> {
    require_user(user)?;
    if skill.trim().is_empty() {
        return Err(Error::missing());
    }
    let row = sqlx::query(&format!("{SELECT},s.instruction{VISIBLE} AND s.id=?2"))
        .bind(user)
        .bind(skill)
        .fetch_optional(c)
        .await?
        .ok_or_else(Error::missing)?;
    let value = item(row, user, true)?;
    if owner && value["isOwner"] != true {
        return Err(Error::denied("仅作者可管理此技能"));
    }
    Ok(value)
}
pub async fn get(db: &Database, user: &str, skill: &str) -> Result<Value> {
    let mut c = db.pool().acquire().await?;
    detail_in(&mut c, user, skill, false).await
}

pub enum State {
    Added(bool),
    Liked(bool),
}
pub async fn set_state(db: &Database, user: &str, skill: &str, action: State) -> Result<Value> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let view = detail_in(&mut tx, user, skill, false).await?;
    let at = now();
    match action {
        State::Added(enabled) => {
            if enabled {
                package::library(
                    &mut tx,
                    db.data_dir(),
                    &Pin::parse(&view)?,
                    package::Capture::Manifest,
                )
                .await?;
            } else {
                package::revoke(&mut tx, Some(user), skill).await?;
            }
            sqlx::query("INSERT INTO user_skill_states(id,user_id,skill_id,installed_version_id,auto_update,added,liked,created_at,updated_at)
             VALUES(?,?,?,?,?,?,0,?,?) ON CONFLICT(user_id,skill_id) DO UPDATE SET added=excluded.added,
             installed_version_id=excluded.installed_version_id,auto_update=excluded.auto_update,updated_at=excluded.updated_at")
             .bind(id()).bind(user).bind(skill).bind(view["versionId"].as_str()).bind(view["autoUpdate"]==true)
             .bind(enabled).bind(&at).bind(&at).execute(&mut *tx).await?;
        }
        State::Liked(on) => {
            sqlx::query("INSERT INTO user_skill_states(id,user_id,skill_id,installed_version_id,auto_update,added,liked,created_at,updated_at)
              VALUES(?,?,?,'',0,0,?,?,?) ON CONFLICT(user_id,skill_id) DO UPDATE SET liked=excluded.liked,updated_at=excluded.updated_at")
              .bind(id()).bind(user).bind(skill).bind(on).bind(&at).bind(&at).execute(&mut *tx).await?;
        }
    }
    let out = detail_in(&mut tx, user, skill, false).await?;
    tx.commit().await?;
    Ok(out)
}

pub async fn versions(db: &Database, user: &str, skill: &str) -> Result<Value> {
    let mut tx = db.pool().begin().await?;
    detail_in(&mut tx, user, skill, true).await?;
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT id,coalesce(version_label,''),content_hash,CAST(created_at AS TEXT)
     FROM skill_versions WHERE skill_id=? ORDER BY created_at DESC,rowid DESC",
    )
    .bind(skill)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(
        json!({"versions":rows.into_iter().map(|(id,label,hash,at)|json!({
        "id":id,"versionLabel":label,"contentHash":hash,"createdAt":at
    })).collect::<Vec<_>>()}),
    )
}

pub enum Read {
    Manifest,
    File(String),
    Bundle,
    Search,
}
pub async fn read(
    db: &Database,
    user: &str,
    skill: &str,
    mode: Read,
) -> Result<(package::Package, Option<Value>)> {
    let mut tx = db.pool().begin().await?;
    let mut view = detail_in(&mut tx, user, skill, false).await?;
    let capture = match mode {
        Read::Manifest => package::Capture::Manifest,
        Read::File(path) => {
            if !package::valid_path(&path) {
                return Err(Error::bad("invalid_skill_path", "技能文件路径无效"));
            }
            package::Capture::Single(path)
        }
        Read::Bundle => package::Capture::All,
        Read::Search => package::Capture::Search,
    };
    let package = package::library(&mut tx, db.data_dir(), &Pin::parse(&view)?, capture).await?;
    tx.commit().await?;
    Ok((package, view.get_mut("marketRelease").map(Value::take)))
}
