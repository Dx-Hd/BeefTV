//! Keep the reference snapshot and logical removal under a single write lock.
//! The caller commits only after every exclusive object has been removed.
use super::{DbError, RESOURCE_SELECT, ResourceRow, SqlitePool};
use crate::{
    models::AssetRow,
    repo_assets,
    repo_refs::{EntityReference, asset_references_in, resource_references_in},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeSet, HashSet};

mod jobs;
pub use jobs::{Job, defer, due, schedule_asset};
pub(super) use jobs::{ensure, track};

type Result<T> = std::result::Result<T, DbError>;
type Write = Transaction<'static, Sqlite>;

pub struct Deletion {
    tx: Write,
    pub files: Vec<File>,
    pub legacy_key: Option<String>,
}

pub struct File {
    pub resource: ResourceRow,
    pub exclusive: bool,
}

impl Deletion {
    pub async fn commit(self) -> Result<()> {
        self.tx.commit().await?;
        Ok(())
    }
    pub async fn rollback(self) -> Result<()> {
        self.tx.rollback().await?;
        Ok(())
    }
}

pub enum Checked<T> {
    Ready(T),
    Blocked(Vec<EntityReference>),
    Changed,
}

struct Asset {
    stamp: String,
    resources: Vec<ResourceRow>,
}

// Include the original versions, representations and storage identities in the
// retry condition. An edited or recreated asset must never inherit an old delete.
async fn snapshot(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
    expected: &str,
) -> Result<Option<Asset>> {
    let Some(row) = sqlx::query_as::<_, AssetRow>(&format!(
        "SELECT {} FROM assets a WHERE a.id=? AND a.user_id=?",
        repo_assets::FIELDS
    ))
    .bind(id)
    .bind(user)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    if !expected.is_empty() && expected != row.status {
        return Err(DbError::Conflict("素材状态已变化，请刷新后重新核对".into()));
    }
    let mut docs: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT v.id,'',coalesce(v.definition_json,'{}') FROM asset_versions v WHERE v.asset_id=?1
         UNION ALL SELECT r.id,coalesce(r.resource_id,''),coalesce(r.metadata_json,'{}')
         FROM asset_representations r JOIN asset_versions v ON v.id=r.asset_version_id
         WHERE v.asset_id=?1 ORDER BY 1,2,3",
    )
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    docs.push((row.id.clone(), String::new(), row.payload_json.clone()));
    let mut ids = BTreeSet::new();
    for (_, resource, raw) in &docs {
        if !resource.trim().is_empty() {
            ids.insert(resource.trim().to_owned());
        }
        if raw.trim().is_empty() {
            continue;
        }
        let doc: Value = serde_json::from_str(raw)
            .map_err(|_| DbError::Conflict("素材或版本内容无法读取，已保留原件".into()))?;
        let mut refs = HashSet::new();
        repo_assets::references(&doc, "", &mut refs, false)?;
        ids.extend(refs.into_iter().map(str::to_owned));
    }
    let resources = sqlx::query_as::<_, ResourceRow>(&format!(
        "{RESOURCE_SELECT} WHERE user_id=? AND id IN (SELECT value FROM json_each(?)) ORDER BY id"
    ))
    .bind(user)
    .bind(serde_json::json!(ids).to_string())
    .fetch_all(db)
    .await?;
    let mut hash = Sha256::new();
    for item in [
        &row.id,
        &row.created_at,
        &row.updated_at,
        &row.status,
        &row.primary_version_id,
        &row.title,
        &row.folder_id,
    ] {
        hash.update(item.as_bytes());
        hash.update([0]);
    }
    for (id, resource, body) in &docs {
        for item in [id, resource, body] {
            hash.update(item.as_bytes());
            hash.update([0]);
        }
    }
    for r in &resources {
        for item in [
            &r.id,
            &r.provider,
            &r.endpoint,
            &r.bucket,
            &r.object_key,
            &r.etag,
            &r.created_at,
        ] {
            hash.update(item.as_bytes());
            hash.update([0]);
        }
    }
    Ok(Some(Asset {
        stamp: hex::encode(hash.finalize()),
        resources,
    }))
}

async fn remove_asset(db: &mut SqliteConnection, user: &str, id: &str) -> Result<()> {
    for sql in [
        "DELETE FROM character_voice_bindings WHERE asset_version_id IN (SELECT id FROM asset_versions WHERE asset_id=?)",
        "DELETE FROM asset_representations WHERE asset_version_id IN (SELECT id FROM asset_versions WHERE asset_id=?)",
        "DELETE FROM asset_versions WHERE asset_id=?",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *db).await?;
    }
    let changed = sqlx::query("DELETE FROM assets WHERE id=? AND user_id=?")
        .bind(id)
        .bind(user)
        .execute(db)
        .await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("素材已变化".into()));
    }
    Ok(())
}

async fn stage(db: &mut SqliteConnection, r: ResourceRow) -> Result<File> {
    let result = sqlx::query("DELETE FROM resources WHERE id=? AND user_id=?")
        .bind(&r.id)
        .bind(&r.user_id)
        .execute(&mut *db)
        .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict("资源已变化".into()));
    }
    sqlx::query("DELETE FROM rs_resource_cleanup WHERE user_id=? AND kind='detached' AND target=?")
        .bind(&r.user_id)
        .bind(&r.id)
        .execute(&mut *db)
        .await?;
    // Check physical aliases across users too. A shared local file has no bucket identity.
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE object_key=?1 AND
          (coalesce(nullif(provider,''),'local')=?2 AND (?2='local' OR
             (rtrim(coalesce(endpoint,''),'/')=rtrim(?3,'/') AND bucket=?4))))",
    )
    .bind(&r.object_key)
    .bind(if r.provider.is_empty() {
        "local"
    } else {
        &r.provider
    })
    .bind(&r.endpoint)
    .bind(&r.bucket)
    .fetch_one(db)
    .await?;
    Ok(File {
        resource: r,
        exclusive: !shared,
    })
}

pub async fn resource(pool: &SqlitePool, user: &str, id: &str) -> Result<Checked<Deletion>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row =
        sqlx::query_as::<_, ResourceRow>(&format!("{RESOURCE_SELECT} WHERE user_id=? AND id=?"))
            .bind(user)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DbError::NotFound("资源不存在".into()))?;
    let refs = resource_references_in(&mut tx, user, id).await?;
    if !refs.is_empty() {
        return Ok(Checked::Blocked(refs));
    }
    let file = stage(&mut tx, row).await?;
    Ok(Checked::Ready(Deletion {
        tx,
        legacy_key: None,
        files: vec![file],
    }))
}

pub async fn prepare(pool: &SqlitePool, user: &str, job: &Job) -> Result<Checked<Deletion>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if job.kind == "legacy" {
        return jobs::legacy(tx, user, job).await;
    }
    let claimed = sqlx::query(
        "DELETE FROM rs_resource_cleanup WHERE user_id=? AND kind=? AND target=? AND stamp=?",
    )
    .bind(user)
    .bind(&job.kind)
    .bind(&job.target)
    .bind(&job.stamp)
    .execute(&mut *tx)
    .await?;
    if claimed.rows_affected() != 1 {
        return Ok(Checked::Changed);
    }
    let id = &job.target;
    let mut files = Vec::new();
    if job.kind == "asset" {
        let Some(asset) = snapshot(&mut tx, user, id, "")
            .await?
            .filter(|a| a.stamp == job.stamp)
        else {
            tx.commit().await?;
            return Ok(Checked::Changed);
        };
        let refs = asset_references_in(&mut tx, user, id).await?;
        if !refs.is_empty() {
            tx.commit().await?;
            return Ok(Checked::Blocked(refs));
        }
        // Ignore only references belonging to the target asset. All its changes
        // stay invisible to other readers until the physical operations succeed.
        remove_asset(&mut tx, user, id).await?;
        for row in asset.resources {
            if resource_references_in(&mut tx, user, &row.id)
                .await?
                .is_empty()
            {
                files.push(stage(&mut tx, row).await?);
            }
        }
    } else if job.kind == "detached" {
        let row = sqlx::query_as::<_, ResourceRow>(&format!(
            "{RESOURCE_SELECT} WHERE id=? AND user_id=? AND provider='local' AND object_key=?
             AND ((status='ready' AND unixepoch(created_at)<=unixepoch()-86400) OR
                  (status IN ('failed','pending') AND unixepoch(updated_at)<=unixepoch()-3600))"
        ))
        .bind(id)
        .bind(user)
        .bind(&job.stamp)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = row else {
            tx.commit().await?;
            return Ok(Checked::Changed);
        };
        let refs = resource_references_in(&mut tx, user, id).await?;
        if !refs.is_empty() {
            jobs::track(&mut tx, &r).await?;
            tx.commit().await?;
            return Ok(Checked::Blocked(refs));
        }
        files.push(stage(&mut tx, r).await?);
    } else {
        return Err(DbError::Conflict("资源清理类型未知".into()));
    }
    Ok(Checked::Ready(Deletion {
        tx,
        legacy_key: None,
        files,
    }))
}
