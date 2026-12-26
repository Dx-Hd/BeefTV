use super::{changed, check_member};
use crate::DbError;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub skill_id: String,
    pub name: String,
    pub description: String,
    pub version_id: String,
    pub version: String,
    pub content_hash: String,
    pub revision: i64,
    pub active: bool,
    #[serde(skip)]
    pub instruction: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grant {
    pub member_id: String,
    pub skill_id: String,
    #[serde(default)]
    pub version_id: String,
    #[serde(default)]
    pub content_hash: String,
    pub expected_revision: i64,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    name: String,
    description: String,
    instruction: String,
    version: String,
    version_id: String,
    hash: String,
    revision: i64,
    active: bool,
    pinned_version: String,
    pinned_hash: String,
    instruction_hash: String,
}

pub(super) fn hash(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn safe_instruction(instruction: &str) -> bool {
    if instruction.trim().is_empty() || instruction.len() > 128 * 1024 || instruction.contains('\0')
    {
        return false;
    }
    let Some(frontmatter) = instruction.trim_start().strip_prefix("---") else {
        return true;
    };
    let Some((frontmatter, _)) = frontmatter.split_once("\n---") else {
        return false;
    };
    let mut requires = false;
    for line in frontmatter.lines().map(str::trim) {
        if let Some(s) = line.strip_prefix("requires:") {
            requires = true;
            if !s.trim().is_empty()
                && s.trim() != "[]"
                && s.trim() != "[beeftv.canvas]"
                && s.trim() != "beeftv.canvas"
            {
                return false;
            }
        } else if requires && line.starts_with('-') {
            if line.trim_start_matches('-').trim() != "beeftv.canvas" {
                return false;
            }
        } else if !line.is_empty() {
            requires = false;
        }
    }
    true
}

// 本地单文件技能没有独立的版本表。版本包含名称和正文摘要，编辑后旧授权自动失效。
async fn list_in(
    db: &mut SqliteConnection,
    team: &str,
    member: &str,
    candidates: bool,
    grants_only: bool,
    primary: bool,
) -> Result<Vec<Skill>, DbError> {
    let has_versions: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='skill_versions')",
    )
    .fetch_one(&mut *db)
    .await?;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT s.id,coalesce(s.name,'') AS name,coalesce(s.description,'') AS description,
            coalesce(s.instruction,'') AS instruction,coalesce(s.version_label,'') AS version,
            coalesce(s.current_version_id,'') AS version_id,coalesce(s.content_hash,'') AS hash,
            coalesce(g.revision,0) AS revision,coalesce(g.active,0) AS active,
            coalesce(g.version_id,'') AS pinned_version,coalesce(g.content_hash,'') AS pinned_hash,
            coalesce(g.instruction_hash,'') AS instruction_hash
         FROM skills s JOIN dxtv_teams t ON t.id=?
         LEFT JOIN team_skill_grants g ON g.skill_id=s.id AND g.member_id=? AND g.team_id=t.id
         WHERE s.status=1 AND s.name<>'' AND (s.is_private=0 OR s.owner_id=t.id
            OR (s.owner_id=t.workspace_id AND (?=1 OR (?=0 AND g.id IS NOT NULL))))
         AND (?=1 OR g.id IS NOT NULL) ORDER BY s.name,s.id LIMIT 501",
    )
    .bind(team)
    .bind(member)
    .bind(primary)
    .bind(candidates)
    .bind(candidates)
    .fetch_all(&mut *db)
    .await?;
    if rows.len() > 500 {
        return Err(DbError::Conflict("可用技能过多，请精简后再试".into()));
    }
    let mut items = Vec::new();
    for mut row in rows {
        if !safe_instruction(&row.instruction) {
            continue;
        }
        if row.version_id.is_empty() {
            row.hash = hash(&row.instruction);
            let fingerprint = hex::encode(Sha256::digest(format!(
                "{}\0{}\0{}\0{}",
                row.id, row.name, row.version, row.hash
            )));
            row.version_id = format!("v-{}", &fingerprint[..32]);
        } else {
            if !has_versions
                || row.hash.len() != 64
                || !row.hash.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let valid:bool=sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM skill_versions WHERE id=? AND skill_id=? AND content_hash=? AND entry_path='SKILL.md')"
            ).bind(&row.version_id).bind(&row.id).bind(&row.hash).fetch_one(&mut *db).await?;
            if !valid {
                continue;
            }
        }
        let active = !candidates
            && row.active
            && row.pinned_version == row.version_id
            && row.pinned_hash == row.hash
            && row.instruction_hash == hash(&row.instruction);
        if !candidates && !grants_only && !active {
            continue;
        }
        items.push(Skill {
            skill_id: row.id,
            name: row.name,
            description: row.description,
            version_id: row.version_id,
            version: row.version,
            content_hash: row.hash,
            revision: if candidates { 0 } else { row.revision },
            active,
            instruction: row.instruction,
        });
    }
    Ok(items)
}

async fn primary(db: &mut SqliteConnection, team: &str, actor: &str) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_members WHERE team_id=? AND id=? AND
        user_id=(SELECT id FROM dxtv_team_users ORDER BY created_at ASC,id ASC LIMIT 1))",
    )
    .bind(team)
    .bind(actor)
    .fetch_one(db)
    .await?)
}

pub async fn list_skills(
    pool: &SqlitePool,
    team: &str,
    actor: &str,
    member: Option<&str>,
    candidates: bool,
) -> Result<Vec<Skill>, DbError> {
    let mut tx = pool.begin().await?;
    let managing = candidates || member.is_some();
    check_member(&mut tx, team, actor, managing, false).await?;
    if let Some(member) = member {
        check_member(&mut tx, team, member, false, false).await?;
    }
    let own = managing && primary(&mut tx, team, actor).await?;
    list_in(
        &mut tx,
        team,
        member.unwrap_or(actor),
        candidates,
        member.is_some(),
        own,
    )
    .await
}

pub async fn change_skill(
    pool: &SqlitePool,
    team: &str,
    actor: &str,
    request: &Grant,
    revoke: bool,
) -> Result<Option<Skill>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_member(&mut tx, team, actor, true, true).await?;
    let now = Utc::now().to_rfc3339();
    let revision = request.expected_revision;
    if !(0..9_007_199_254_740_991_i64).contains(&revision) {
        return Err(changed());
    }
    if revoke {
        let changed_rows = sqlx::query(
            "UPDATE team_skill_grants SET active=0,revision=revision+1,updated_at=?,updated_by=?
             WHERE team_id=? AND member_id=? AND skill_id=? AND active=1 AND revision=?",
        )
        .bind(&now)
        .bind(actor)
        .bind(team)
        .bind(&request.member_id)
        .bind(&request.skill_id)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
        if changed_rows.rows_affected() != 1 {
            return Err(changed());
        }
        tx.commit().await?;
        return Ok(None);
    }
    check_member(&mut tx, team, &request.member_id, false, false).await?;
    let own = primary(&mut tx, team, actor).await?;
    let mut skill = list_in(&mut tx, team, actor, true, false, own)
        .await?
        .into_iter()
        .find(|s| {
            s.skill_id == request.skill_id
                && s.version_id == request.version_id
                && s.content_hash == request.content_hash
        })
        .ok_or_else(changed)?;
    let result = if revision == 0 {
        sqlx::query(
            "INSERT INTO team_skill_grants(id,team_id,member_id,skill_id,version_id,content_hash,revision,active,updated_by,created_at,updated_at,instruction_hash)
             VALUES(?,?,?,?,?,?,1,1,?,?,?,?) ON CONFLICT(team_id,member_id,skill_id) DO NOTHING"
        ).bind(Uuid::new_v4().to_string()).bind(team).bind(&request.member_id).bind(&skill.skill_id)
          .bind(&skill.version_id).bind(&skill.content_hash).bind(actor).bind(&now).bind(&now).bind(hash(&skill.instruction)).execute(&mut *tx).await?
    } else {
        sqlx::query(
            "UPDATE team_skill_grants SET version_id=?,content_hash=?,active=1,revision=revision+1,updated_by=?,updated_at=?,instruction_hash=?
             WHERE team_id=? AND member_id=? AND skill_id=? AND revision=?"
        ).bind(&skill.version_id).bind(&skill.content_hash).bind(actor).bind(&now).bind(hash(&skill.instruction))
          .bind(team).bind(&request.member_id).bind(&skill.skill_id).bind(revision).execute(&mut *tx).await?
    };
    if result.rows_affected() != 1 {
        return Err(changed());
    }
    tx.commit().await?;
    skill.revision = revision + 1;
    skill.active = true;
    Ok(Some(skill))
}

pub async fn resolve_skills(
    pool: &SqlitePool,
    team_id: &str,
    member_id: &str,
    ids: &[String],
) -> Result<Vec<String>, DbError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut tx = pool.begin().await?;
    resolve_in(&mut tx, team_id, member_id, ids).await
}

/// 识别自然语言引用时也保留曾经授权、现已撤销的名称，避免静默丢弃所选技能后继续扣费。
pub async fn member_mentions(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    prompt: &str,
) -> Result<Vec<Skill>, DbError> {
    let mut tx = pool.begin().await?;
    check_member(&mut tx, team, member, false, true).await?;
    let mut items = list_in(&mut tx, team, member, false, true, false).await?;
    items.retain(|item| {
        prompt.split('@').skip(1).any(|section| {
            section.strip_prefix(&item.name).is_some_and(|rest| {
                rest.chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-')
            })
        }) || prompt.contains(&format!("@[skill:{}]", item.skill_id))
    });
    Ok(items)
}
async fn resolve_in(
    db: &mut SqliteConnection,
    team_id: &str,
    member_id: &str,
    ids: &[String],
) -> Result<Vec<String>, DbError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    if ids.len() > 4 {
        return Err(DbError::Conflict("每次最多使用 4 个团队技能".into()));
    }
    check_member(db, team_id, member_id, false, true).await?;
    let eligible = list_in(db, team_id, member_id, false, false, false).await?;
    ids.iter()
        .enumerate()
        .map(|(index, id)| {
            let skill = eligible
                .iter()
                .find(|s| s.skill_id == *id && s.active && !ids[..index].contains(id))
                .ok_or_else(|| DbError::Conflict("所引用技能未获授权、已更改或已停用".into()))?;
            Ok(format!(
                "【团队技能 {}】\n{}",
                skill.name,
                skill
                    .instruction
                    .chars()
                    .take(32_000 / ids.len())
                    .collect::<String>()
            ))
        })
        .collect()
}

/// 仅供首发前核对。已有上游号、重试取回和取消必须沿用原回执。
pub async fn verify_task_skills(
    pool: &SqlitePool,
    team_id: &str,
    task_id: &str,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let (member,prompt,input):(String,String,String)=sqlx::query_as(
        "SELECT j.member_id,coalesce(t.prompt,''),coalesce(t.input_json,'{}')
         FROM rs_team_jobs j JOIN tasks t ON t.id=j.task_id AND t.user_id=j.team_id WHERE j.team_id=? AND j.task_id=?"
    ).bind(team_id).bind(task_id).fetch_optional(&mut *tx).await?.ok_or_else(changed)?;
    let data: serde_json::Value = serde_json::from_str(&input).map_err(|_| changed())?;
    if !data.is_object() || data.get("teamAi").is_some_and(|meta| !meta.is_object()) {
        return Err(changed());
    }
    let direct = data.get("skillIds");
    let ai = data["teamAi"].get("skillIds");
    if direct.is_some() && ai.is_some() && ai != direct {
        return Err(changed());
    }
    let Some(list) = direct.or(ai) else {
        return Ok(());
    };
    let ids: Vec<String> = serde_json::from_value(list.clone()).map_err(|_| changed())?;
    for text in resolve_in(&mut tx, team_id, &member, &ids).await? {
        if !prompt.contains(text.trim_end()) {
            return Err(changed());
        }
    }
    Ok(())
}
