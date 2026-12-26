//! 复用 Go 内置目录。首次接入旧库时，已有部分内置项表示缺项可能是用户删除的，不能按名称补回。
use super::*;
use serde::Deserialize;
use std::collections::HashSet;

const DEFINITIONS: &[u8] =
    include_bytes!("../../../../../backend/internal/skills/seed/skills.json");

#[derive(Deserialize)]
struct Author {
    name: String,
    avatar_url: String,
}
#[derive(Deserialize)]
struct Builtin {
    skill_id: String,
    skill_name: String,
    description: String,
    instruction: String,
    #[serde(default)]
    files: BTreeMap<String, String>,
    status: i64,
    markdown_url: String,
    create_time: i64,
    update_time: i64,
    source: i64,
    tag: String,
    sort_weight: i64,
    is_private: bool,
    like_count: i64,
    owner_uid: String,
    effective_user: Author,
    showcase_media: Option<Vec<Media>>,
    added_count: i64,
    extra_info: String,
    #[serde(default)]
    default_added: bool,
}

pub fn default_ids() -> Result<&'static [String]> {
    static IDS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    if let Some(ids) = IDS.get() {
        return Ok(ids);
    }
    let items: Vec<Builtin> = serde_json::from_slice(DEFINITIONS).map_err(|_| invalid())?;
    Ok(IDS.get_or_init(|| {
        items
            .into_iter()
            .filter(|s| s.default_added)
            .map(|s| s.skill_id)
            .collect()
    }))
}

fn stamp(ms: i64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|time| time.to_rfc3339())
        .ok_or_else(invalid)
}

async fn create(db: &Database, c: &mut SqliteConnection, mut item: Builtin) -> Result<Pending> {
    let id = &item.skill_id;
    if id.is_empty()
        || item.owner_uid.trim().is_empty()
        || item.status != 1
        || item.is_private
        || item.files.contains_key("SKILL.md")
    {
        return Err(invalid());
    }
    item.files
        .insert("SKILL.md".into(), item.instruction.trim().into());
    let files = item
        .files
        .into_iter()
        .map(|(path, text)| (path, text.into_bytes()))
        .collect();
    let archive = Pending::stage(db, id, "1", files).await?;
    let media =
        serde_json::to_string(&item.showcase_media.unwrap_or_default()).map_err(|_| invalid())?;
    let created = stamp(item.create_time)?;
    let updated = stamp(item.update_time)?;
    sqlx::query("INSERT INTO skills(id,owner_id,author_name,author_avatar_url,name,description,source_type,
        sync_status,last_checked_at,last_synced_at,status,source,tag,sort_weight,is_private,markdown_url,
        showcase_media_json,extra_info,initial_like_count,initial_added_count,created_at,updated_at)
        VALUES (?,?,?,?,?,?,'builtin','synced',?,?,1,?,?,?,0,?,?,?,?,?,?,?)")
        .bind(id).bind(&item.owner_uid).bind(item.effective_user.name.trim()).bind(item.effective_user.avatar_url.trim())
        .bind(item.skill_name.trim()).bind(item.description.trim()).bind(&updated).bind(&updated)
        .bind(item.source).bind(&item.tag).bind(item.sort_weight).bind(item.markdown_url.trim()).bind(media)
        .bind(item.extra_info.trim()).bind(item.like_count).bind(item.added_count).bind(created).bind(&updated)
        .execute(&mut *c).await?;
    archive.record(c).await?;
    Ok(archive)
}

pub async fn seed(db: &Database, user: &str) -> Result<()> {
    require_user(user)?;
    let definitions =
        tokio::task::spawn_blocking(|| serde_json::from_slice::<Vec<Builtin>>(DEFINITIONS))
            .await
            .map_err(|_| stored())?
            .map_err(|_| invalid())?;
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let applied: Vec<String> =
        sqlx::query_scalar("SELECT skill_id FROM rs_skill_seed_state WHERE user_id=?")
            .bind(user)
            .fetch_all(&mut *tx)
            .await?;
    let mut known: HashSet<_> = applied.into_iter().collect();
    let previous = known.is_empty()
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM skills WHERE source_type='builtin')",
        )
        .fetch_one(&mut *tx)
        .await?;
    let mut archives = Vec::new();
    let at = now();
    for item in definitions {
        let skill = item.skill_id.clone();
        let fresh = known.insert(skill.clone());
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM skills WHERE id=?)")
            .bind(&skill)
            .fetch_one(&mut *tx)
            .await?;
        let add = item.default_added;
        let author = item.owner_uid.clone();
        if exists {
            if let Some(repaired) =
                recovery::builtin(db, &mut tx, &skill, &author, item.instruction, item.files)
                    .await?
            {
                archives.push(repaired);
            }
        } else if fresh && !previous {
            archives.push(create(db, &mut tx, item).await?);
        }
        if !fresh {
            continue;
        }
        if add {
            // 已持有的市场版本优先。历史状态（含主动停用和选择旧版）完全保留。
            sqlx::query("INSERT INTO user_skill_states(id,user_id,skill_id,installed_version_id,added,liked,auto_update,created_at,updated_at)
                SELECT ?1,?2,s.id,v.id,NOT EXISTS(SELECT 1 FROM skills m WHERE m.owner_id=?2 AND m.source_type='market'
                   AND m.source_ref=s.id AND m.status=1),0,0,?3,?3
                FROM skills s JOIN skill_versions v ON v.skill_id=s.id AND v.id=s.current_version_id
                WHERE s.id=?4 AND s.owner_id=?5 AND s.source_type='builtin' AND s.status=1 AND s.is_private=0
                ON CONFLICT(user_id,skill_id) DO NOTHING")
                .bind(id()).bind(user).bind(&at).bind(&skill).bind(&author).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO rs_skill_seed_state(user_id,skill_id,created_at) VALUES(?,?,?)")
            .bind(user)
            .bind(skill)
            .bind(&at)
            .execute(&mut *tx)
            .await?;
    }
    commit(tx, archives).await?;
    Ok(())
}
