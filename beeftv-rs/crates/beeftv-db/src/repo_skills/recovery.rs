//! 只用可独立核对摘要的本地完整内容修复缺包，不从同名技能补文件。
use super::*;
use std::path::Path;

#[derive(sqlx::FromRow)]
struct Local {
    skill: String,
    current: String,
    label: String,
    digest: String,
    valid: bool,
}
const LOCAL:&str="SELECT s.id AS skill,coalesce(s.current_version_id,'') AS current,
    coalesce(nullif(s.version_label,''),'1') AS label,s.content_hash AS digest,
    EXISTS(SELECT 1 FROM skill_versions v WHERE v.skill_id=s.id AND v.id=s.current_version_id
    AND v.content_hash=s.content_hash AND v.file_count=(SELECT COUNT(*) FROM skill_files WHERE skill_version_id=v.id)) AS valid
    FROM skills s WHERE s.status=1 AND length(s.content_hash)=64";
impl Local {
    fn present(&self, dir: &Path) -> bool {
        self.valid && package::archive_path(dir, &self.skill, &self.current, false).is_ok()
    }
    async fn repair(
        &self,
        db: &Database,
        c: &mut SqliteConnection,
        files: Files,
    ) -> Result<Option<Pending>> {
        if publication::manifest(&files)?.1 != self.digest {
            return Ok(None);
        }
        let archive = Pending::stage(db, &self.skill, &self.label, files).await?;
        archive.record(c).await?;
        // 新版本保持原有开关，不签发旧版的脚本或团队授权。旧会话仍明确指向旧版。
        sqlx::query("UPDATE user_skill_states SET installed_version_id=?,updated_at=? WHERE skill_id=?
          AND (installed_version_id=? OR NOT EXISTS(SELECT 1 FROM skill_versions v
            WHERE v.skill_id=user_skill_states.skill_id AND v.id=user_skill_states.installed_version_id))")
            .bind(&archive.pin.version_id).bind(now()).bind(&self.skill).bind(&self.current).execute(c).await?;
        Ok(Some(archive))
    }
}

pub(super) async fn single_file(db: &Database, c: &mut SqliteConnection) -> Result<Vec<Pending>> {
    let mut pending = Vec::new();
    let items: Vec<Local> = sqlx::query_as(&format!(
        "{LOCAL} AND s.file_count=1 AND s.source_type IN ('markdown','zip')"
    ))
    .fetch_all(&mut *c)
    .await?;
    for item in items {
        if item.present(db.data_dir()) {
            continue;
        }
        let entry: String =
            sqlx::query_scalar("SELECT coalesce(instruction,'') FROM skills WHERE id=?")
                .bind(&item.skill)
                .fetch_one(&mut *c)
                .await?;
        if !entry.trim().is_empty()
            && let Some(archive) = item
                .repair(
                    db,
                    c,
                    Files::from([("SKILL.md".into(), entry.into_bytes())]),
                )
                .await?
        {
            pending.push(archive)
        }
    }
    Ok(pending)
}

pub(super) async fn builtin(
    db: &Database,
    c: &mut SqliteConnection,
    id: &str,
    owner: &str,
    entry: String,
    aux: BTreeMap<String, String>,
) -> Result<Option<Pending>> {
    let row: Option<Local> = sqlx::query_as(&format!(
        "{LOCAL} AND s.id=? AND s.owner_id=? AND s.source_type='builtin'
        AND s.instruction=?"
    ))
    .bind(id)
    .bind(owner)
    .bind(entry.trim())
    .fetch_optional(&mut *c)
    .await?;
    let Some(item) = row else { return Ok(None) };
    if item.present(db.data_dir()) {
        return Ok(None);
    }
    let mut files: Files = aux
        .into_iter()
        .map(|(path, body)| (path, body.into_bytes()))
        .collect();
    files.insert("SKILL.md".into(), entry.trim().as_bytes().to_vec());
    item.repair(db, c, files).await
}

pub(super) async fn retire(c: &mut SqliteConnection) -> Result<()> {
    let external:Vec<String>=sqlx::query_scalar("SELECT id FROM skills WHERE source_type='local'
        AND (coalesce(source_url,'')<>'' OR coalesce(current_version_id,'')<>'' OR source<>0)
        AND (status=1 OR auto_update=1 OR EXISTS(SELECT 1 FROM user_skill_states u WHERE u.skill_id=skills.id AND (u.added=1 OR u.auto_update=1)))")
        .fetch_all(&mut *c).await?;
    for skill in external {
        package::revoke(c, None, &skill).await?;
        sqlx::query("UPDATE skills SET status=0,auto_update=0 WHERE id=?")
            .bind(&skill)
            .execute(&mut *c)
            .await?;
        sqlx::query("UPDATE user_skill_states SET added=0,auto_update=0 WHERE skill_id=?")
            .bind(skill)
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}
