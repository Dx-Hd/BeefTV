//! 个人工作区技能库。版本只追加，持有状态和当前版本指针与包清单在同一事务内提交。
use crate::{
    Database, DbError,
    repo_skill_context::{Error, Pin, Result, package, publication},
};
use chrono::Utc;
use sqlx::SqliteConnection;
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;

mod builtin;
mod library;
mod market;
pub use builtin::default_ids;
pub use builtin::seed;
pub use market::{fork_market, install_market};
mod mutate;
pub use mutate::{
    Metadata, Source, Sync, Update, auto_updates, delete, edit, install, rollback, sync_result,
    sync_target,
};
mod plugins;
mod recovery;
pub use library::{CATEGORIES, Media, Query, Read, State, get, list, read, set_state, versions};
pub use plugins::{Plugin, sync_plugins};

fn require_user(user: &str) -> Result<()> {
    if user.trim().is_empty() {
        return Err(Error::denied("请选择当前工作区"));
    }
    Ok(())
}

pub type Files = BTreeMap<String, Vec<u8>>;

fn id() -> String {
    Uuid::new_v4().to_string()
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn stored() -> Error {
    Error {
        status: 500,
        reason: "skill_storage_error",
        message: "读取或保存技能包失败",
    }
}
fn invalid() -> Error {
    Error::bad("invalid_skill_package", "技能名称、说明或文件内容无效")
}

/// 归档采用唯一文件名。写库失败（包括任务被取消）时只能清理本次生成的包。
struct Pending {
    path: Option<PathBuf>,
    pin: Pin,
    manifest: Vec<package::File>,
    total: i64,
    entry: String,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}
impl Pending {
    async fn stage(db: &Database, skill: &str, label: &str, files: Files) -> Result<Self> {
        let dir = db.data_dir().to_owned();
        let mut pin = Pin {
            skill_id: skill.into(),
            version_id: id(),
            version: label.into(),
            ..Default::default()
        };
        tokio::task::spawn_blocking(move || {
            let entry = std::str::from_utf8(files.get("SKILL.md").ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            if entry.trim().is_empty() || entry.contains('\0') {
                return Err(invalid());
            }
            let (manifest, hash, total) = publication::manifest(&files)?;
            pin.content_hash = hash;
            let path = package::write_archive(&dir, &pin, &files)?;
            Ok(Self {
                path: Some(path),
                pin,
                manifest,
                total,
                entry: entry.to_owned(),
            })
        })
        .await
        .map_err(|_| stored())?
    }

    async fn record(&self, c: &mut SqliteConnection) -> Result<()> {
        publication::insert_version(c, &self.pin, &self.manifest, self.total).await?;
        sqlx::query("UPDATE skills SET instruction=?,current_version_id=?,version_label=?,content_hash=?,file_count=?,total_bytes=?
          WHERE id=?").bind(&self.entry).bind(&self.pin.version_id).bind(&self.pin.version)
          .bind(&self.pin.content_hash).bind(self.manifest.len() as i64).bind(self.total)
          .bind(&self.pin.skill_id).execute(c).await?;
        Ok(())
    }
}

// SQLite 在独立线程执行 COMMIT。请求中途断开时，必须等提交结果确定后才能决定是否删包。
async fn commit(
    tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    mut archives: Vec<Pending>,
) -> std::result::Result<(), sqlx::Error> {
    if archives.is_empty() {
        return tx.commit().await;
    }
    tokio::spawn(async move {
        tx.commit().await?;
        for archive in &mut archives {
            archive.path = None;
        }
        Ok(())
    })
    .await
    .map_err(|_| sqlx::Error::Protocol("技能包提交中断".into()))?
}

/// 早期 Rust 的 upsert_skill 只保存了正文，没有版本或关联行。不能用正文重建
/// 已有 Go 版本、已退场的共享目录或插件包，否则会丢失脚本和引用文件。
pub async fn migrate(db: &Database) -> std::result::Result<(), DbError> {
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS rs_skill_seed_state (user_id TEXT NOT NULL,skill_id TEXT NOT NULL,
        created_at TEXT NOT NULL,PRIMARY KEY(user_id,skill_id))").execute(&mut *tx).await?;
    let to_db = |e: Error| DbError::Conflict(e.message.to_owned());
    recovery::retire(&mut tx).await.map_err(to_db)?;
    if db.data_dir() == std::path::Path::new(":memory:") {
        tx.commit().await?;
        return Ok(());
    }
    let legacy: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT id,owner_id,instruction,coalesce(nullif(version_label,''),'1.0.0') FROM skills s
         WHERE status=1 AND trim(owner_id)<>'' AND trim(instruction)<>'' AND coalesce(source,0)=0
           AND coalesce(source_type,'') IN ('local','markdown','') AND coalesce(source_url,'')=''
           AND coalesce(file_count,0)<=1
           AND coalesce(current_version_id,'')='' AND coalesce(content_hash,'')=''
           AND NOT EXISTS (SELECT 1 FROM skill_versions v WHERE v.skill_id=s.id)",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut pending = recovery::single_file(db, &mut tx).await.map_err(to_db)?;
    for (skill, owner, entry, label) in legacy {
        let files = BTreeMap::from([("SKILL.md".into(), entry.into_bytes())]);
        let archive = Pending::stage(db, &skill, &label, files)
            .await
            .map_err(to_db)?;
        archive.record(&mut tx).await.map_err(to_db)?;
        sqlx::query("UPDATE skills SET source_type='markdown',source=1,tag=coalesce(nullif(tag,''),'others') WHERE id=?")
            .bind(&skill).execute(&mut *tx).await?;
        install_state(&mut tx, &owner, &skill, &archive.pin.version_id, false)
            .await
            .map_err(to_db)?;
        pending.push(archive);
    }
    commit(tx, pending).await?;
    Ok(())
}

// 升级仅推进已持有版本，不能重新启用用户停用的技能，也不能改动点赞。
async fn install_state(
    c: &mut SqliteConnection,
    user: &str,
    skill: &str,
    version: &str,
    auto: bool,
) -> Result<()> {
    let at = now();
    sqlx::query("INSERT INTO user_skill_states(id,user_id,skill_id,installed_version_id,auto_update,added,liked,created_at,updated_at)
        VALUES (?,?,?,?,?,1,0,?,?) ON CONFLICT(user_id,skill_id) DO UPDATE SET
        installed_version_id=excluded.installed_version_id,auto_update=excluded.auto_update,updated_at=excluded.updated_at")
        .bind(id()).bind(user).bind(skill).bind(version).bind(auto).bind(&at).bind(&at).execute(c).await?;
    Ok(())
}
