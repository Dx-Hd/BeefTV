//! 个人风格是可重复使用的独立记录。项目保留自己的结构化快照，删除风格不级联删除项目。
use crate::DbError;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, SqlitePool};
use std::collections::{BTreeSet, HashSet};
use uuid::Uuid;

type Result<T> = std::result::Result<T, DbError>;

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for q in [
        "CREATE TABLE IF NOT EXISTS style_profiles(id TEXT PRIMARY KEY,user_id TEXT NOT NULL,name TEXT NOT NULL,
           description TEXT,cover_url TEXT,tags_json TEXT,profile_json TEXT NOT NULL,favorite INTEGER NOT NULL DEFAULT 0,
           last_used_at TEXT,revision INTEGER NOT NULL,created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE INDEX IF NOT EXISTS idx_style_profiles_user_updated ON style_profiles(user_id,updated_at)",
        "CREATE TABLE IF NOT EXISTS rs_style_preset_activity(user_id TEXT NOT NULL,preset_id TEXT NOT NULL,
         favorite INTEGER NOT NULL DEFAULT 0,last_used_at TEXT,PRIMARY KEY(user_id,preset_id))",
    ]{sqlx::query(q).execute(&mut *tx).await?;}
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    id: String,
    user_id: String,
    name: String,
    description: String,
    cover_url: String,
    tags_json: String,
    profile_json: String,
    favorite: bool,
    last_used_at: Option<String>,
    revision: i64,
    created_at: String,
    updated_at: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Write {
    pub profile_json: String,
    pub expected_revision: Option<i64>,
}

const SELECT:&str="SELECT id,user_id,name,coalesce(description,'') description,coalesce(cover_url,'') cover_url,
 coalesce(tags_json,'[]') tags_json,profile_json,coalesce(favorite,0) favorite,CAST(last_used_at AS TEXT) last_used_at,
 revision,coalesce(CAST(created_at AS TEXT),'') created_at,coalesce(CAST(updated_at AS TEXT),'') updated_at
 FROM style_profiles WHERE user_id=?";

pub async fn list(pool: &SqlitePool, user: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let profiles = sqlx::query_as::<_, Profile>(&format!(
        "{SELECT} ORDER BY favorite DESC,updated_at DESC,id"
    ))
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    let activity:Vec<(String,bool,Option<String>)>=sqlx::query_as("SELECT preset_id,favorite,last_used_at FROM rs_style_preset_activity WHERE user_id=? ORDER BY last_used_at DESC,preset_id").bind(user).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(
        json!({"profiles":profiles,"presetActivity":activity.into_iter().map(|(id,f,t)|json!({"id":id,"favorite":f,"lastUsedAt":t})).collect::<Vec<_>>()}),
    )
}

fn bad() -> DbError {
    DbError::Invalid("风格配置不完整或格式错误".into())
}
fn missing() -> DbError {
    DbError::NotFound("未找到个人风格".into())
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}
fn strings<'a>(v: &'a Value, k: &str, limit: usize) -> Result<Vec<&'a str>> {
    if v[k].is_null() {
        return Ok(vec![]);
    }
    let values = v[k]
        .as_array()
        .filter(|a| a.len() <= limit)
        .ok_or_else(bad)?;
    let mut out = Vec::new();
    for item in values {
        let s = item.as_str().ok_or_else(bad)?.trim();
        if !s.is_empty() {
            out.push(s);
        }
    }
    Ok(out)
}

fn safe_url(value: &str, refs: &mut BTreeSet<String>, cover: bool) -> Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    if value.chars().any(char::is_control)
        || value.len() > 4096
        || value.contains('\\')
        || value.starts_with("//")
    {
        return Err(bad());
    }
    if cover && value.starts_with("data:image/") {
        return Ok(());
    }
    let raw = if value.starts_with('/') {
        format!("https://workspace.invalid{value}")
    } else {
        value.to_owned()
    };
    let url = url::Url::parse(&raw).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().replace(['-', '_'], "").as_str(),
                "apikey"
                    | "accesskey"
                    | "token"
                    | "accesstoken"
                    | "secretkey"
                    | "signature"
                    | "xamzsignature"
                    | "authorization"
                    | "ticket"
            )
        })
    {
        return Err(DbError::Invalid("画风素材不能保存临时地址或凭据".into()));
    }
    if let Some(path) = url.path().strip_prefix("/api/resources/") {
        let id = path
            .split('/')
            .next()
            .filter(|v| !v.is_empty())
            .ok_or_else(bad)?;
        refs.insert(id.to_owned());
    }
    Ok(())
}

fn asset(v: &mut Value, refs: &mut BTreeSet<String>) -> Result<()> {
    let obj = v.as_object_mut().ok_or_else(bad)?;
    obj.retain(|k, _| {
        matches!(
            k.as_str(),
            "id" | "kind"
                | "provider"
                | "title"
                | "enabled"
                | "sourceId"
                | "sourceUrl"
                | "model"
                | "version"
                | "baseModels"
                | "triggerWords"
                | "promptFragment"
                | "weight"
                | "parameters"
                | "referenceUrls"
                | "referenceResourceIds"
                | "status"
                | "license"
        )
    });
    if let Some(params) = obj.get_mut("parameters").filter(|p| !p.is_null()) {
        params
            .as_object_mut()
            .ok_or_else(bad)?
            .retain(|k, _| matches!(k.as_str(), "sampler" | "steps" | "cfg" | "size"));
        if (!params["steps"].is_null()
            && !params["steps"]
                .as_i64()
                .is_some_and(|v| (1..=200).contains(&v)))
            || (!params["cfg"].is_null()
                && !params["cfg"]
                    .as_f64()
                    .is_some_and(|v| (0.0..=50.0).contains(&v)))
            || ["sampler", "size"]
                .iter()
                .any(|k| !params[*k].is_null() && !params[*k].is_string())
        {
            return Err(bad());
        }
    }
    if let Some(info) = obj.get_mut("license").filter(|p| !p.is_null()) {
        info.as_object_mut()
            .ok_or_else(bad)?
            .retain(|k, _| matches!(k.as_str(), "commercial" | "note" | "source" | "capturedAt"));
        if (!info["commercial"].is_null() && !info["commercial"].is_boolean())
            || ["note", "source", "capturedAt"]
                .iter()
                .any(|k| !info[*k].is_null() && !info[*k].is_string())
        {
            return Err(bad());
        }
        if text(info, "source").contains("://") {
            safe_url(text(info, "source"), refs, false)?;
        }
    }
    if ["id", "provider", "title"]
        .iter()
        .any(|key| text(v, key).is_empty())
        || !matches!(
            text(v, "kind"),
            "lora" | "template" | "prompt" | "reference"
        )
        || !matches!(text(v, "status"), "draft" | "validated" | "unavailable")
        || (!v["enabled"].is_null() && !v["enabled"].is_boolean())
        || (!v["weight"].is_null()
            && !v["weight"]
                .as_f64()
                .is_some_and(|n| (0.0..=2.0).contains(&n)))
        || [
            "sourceUrl",
            "sourceId",
            "model",
            "version",
            "promptFragment",
        ]
        .iter()
        .any(|k| !v[*k].is_null() && !v[*k].is_string())
    {
        return Err(bad());
    }
    strings(v, "baseModels", 20)?;
    let triggers = strings(v, "triggerWords", 50)?;
    let ids = strings(v, "referenceResourceIds", 20)?;
    let urls = strings(v, "referenceUrls", 20)?;
    safe_url(text(v, "sourceUrl"), refs, false)?;
    for u in &urls {
        safe_url(u, refs, false)?;
    }
    refs.extend(ids.iter().map(|id| (*id).to_owned()));
    let normalized_ids = json!(ids);
    if text(v, "status") == "validated" {
        let ready = match text(v, "kind") {
            "lora" => !text(v, "sourceId").is_empty() || !text(v, "sourceUrl").is_empty(),
            "reference" => !urls.is_empty() || !ids.is_empty(),
            _ => !triggers.is_empty() || !text(v, "promptFragment").is_empty(),
        };
        if !ready {
            return Err(DbError::Invalid(
                "已验证风格资产缺少来源、参考图或提示词".into(),
            ));
        }
    }
    if !v["referenceResourceIds"].is_null() {
        v["referenceResourceIds"] = normalized_ids;
    }
    Ok(())
}

pub struct Prepared {
    doc: Value,
    refs: BTreeSet<String>,
    expected_revision: Option<i64>,
}

impl Prepared {
    pub fn resource_ids(&self) -> Vec<&str> {
        self.refs.iter().map(String::as_str).collect()
    }
}

pub fn prepare(req: Write) -> Result<Prepared> {
    if req.profile_json.len() > 256 << 10 {
        return Err(DbError::Invalid("风格配置超过 256 KiB".into()));
    }
    let mut doc: Value = serde_json::from_str(&req.profile_json).map_err(|_| bad())?;
    let fields = doc.as_object_mut().ok_or_else(bad)?;
    fields.retain(|k, _| {
        matches!(
            k.as_str(),
            "schemaVersion"
                | "presetId"
                | "title"
                | "description"
                | "tags"
                | "prompt"
                | "negativePrompt"
                | "coverUrl"
                | "sourceProfileId"
                | "selection"
                | "assets"
                | "executionPolicy"
                | "source"
                | "revision"
        )
    });
    if doc["schemaVersion"] != 1
        || !doc["revision"].as_i64().is_some_and(|r| r > 0)
        || !matches!(text(&doc, "source"), "user" | "builtin" | "external")
        || !matches!(
            text(&doc, "executionPolicy"),
            "" | "compatible-fallback" | "strict-assets"
        )
        || ["title", "prompt", "presetId"]
            .iter()
            .any(|k| text(&doc, k).is_empty())
        || [
            "description",
            "negativePrompt",
            "coverUrl",
            "executionPolicy",
        ]
        .iter()
        .any(|k| !doc[*k].is_null() && !doc[*k].is_string())
        || text(&doc, "title").chars().count() > 80
        || text(&doc, "description").chars().count() > 500
        || text(&doc, "negativePrompt").len() > 64 << 10
    {
        return Err(bad());
    }
    if !doc["selection"].is_null() {
        let choices = doc["selection"]
            .as_object()
            .filter(|s| s.len() <= 20)
            .ok_or_else(bad)?;
        if choices.iter().any(|(k, v)| {
            k.trim().is_empty()
                || k.chars().count() > 64
                || v.as_str().is_none_or(|v| v.chars().count() > 200)
        }) {
            return Err(bad());
        }
    }
    let mut refs = BTreeSet::new();
    safe_url(text(&doc, "coverUrl"), &mut refs, true)?;
    let mut ids = HashSet::new();
    for item in doc["assets"]
        .as_array_mut()
        .filter(|a| a.len() <= 20)
        .ok_or_else(bad)?
    {
        asset(item, &mut refs)?;
        if !ids.insert(text(item, "id").to_owned()) {
            return Err(DbError::Invalid("风格资产 ID 重复".into()));
        }
    }
    for k in ["title", "description", "negativePrompt", "coverUrl"] {
        doc[k] = json!(text(&doc, k));
    }
    doc["tags"] = json!(strings(&doc, "tags", 20)?);
    doc["source"] = json!("user");
    Ok(Prepared {
        doc,
        refs,
        expected_revision: req.expected_revision,
    })
}

pub async fn save(
    pool: &SqlitePool,
    user: &str,
    id: Option<&str>,
    req: Prepared,
) -> Result<Profile> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !req.refs.is_empty() {
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM resources WHERE user_id=? AND kind='image' AND status='ready' AND id IN (SELECT value FROM json_each(?))").bind(user).bind(json!(req.refs).to_string()).fetch_one(&mut *tx).await?;
        if count != req.refs.len() as i64 {
            return Err(DbError::Invalid(
                "风格只能引用当前工作区已就绪的参考图".into(),
            ));
        }
    }
    let (key, rev) = if let Some(key) = id {
        let current: i64 =
            sqlx::query_scalar("SELECT revision FROM style_profiles WHERE user_id=? AND id=?")
                .bind(user)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(missing)?;
        if let Some(expected) = req.expected_revision
            && expected != current
        {
            return Err(DbError::RevisionConflict {
                expected,
                actual: current,
            });
        }
        (key.to_owned(), current.checked_add(1).ok_or_else(bad)?)
    } else {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM style_profiles WHERE user_id=?")
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
        if n >= 200 {
            return Err(DbError::Invalid("我的风格最多保存 200 个".into()));
        }
        (Uuid::new_v4().to_string(), 1)
    };
    let mut doc = req.doc;
    doc["presetId"] = json!(key);
    doc["sourceProfileId"] = json!(key);
    doc["revision"] = json!(rev);
    if doc.to_string().len() > 256 << 10 {
        return Err(bad());
    }
    let n=sqlx::query("INSERT INTO style_profiles(id,user_id,name,description,cover_url,tags_json,profile_json,favorite,revision,created_at,updated_at)
        VALUES(?1,?2,?3,?4,?5,?6,?7,0,?8,?9,?9) ON CONFLICT(id) DO UPDATE SET name=excluded.name,description=excluded.description,
        cover_url=excluded.cover_url,tags_json=excluded.tags_json,profile_json=excluded.profile_json,
        updated_at=excluded.updated_at,revision=excluded.revision WHERE style_profiles.user_id=excluded.user_id AND style_profiles.revision+1=excluded.revision")
        .bind(&key).bind(user).bind(text(&doc,"title")).bind(text(&doc,"description")).bind(text(&doc,"coverUrl")).bind(doc["tags"].to_string())
        .bind(doc.to_string()).bind(rev).bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
    if n.rows_affected() != 1 {
        return Err(DbError::Conflict("画风资料已变更".into()));
    }
    let row = sqlx::query_as::<_, Profile>(&format!("{SELECT} AND id=?"))
        .bind(user)
        .bind(&key)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(row)
}

pub enum Change {
    Favorite(bool),
    Touch,
    Delete,
}
pub async fn change(pool: &SqlitePool, user: &str, id: &str, op: Change) -> Result<()> {
    let q = match op {
        Change::Favorite(f) => sqlx::query(
            "UPDATE style_profiles SET favorite=?,updated_at=? WHERE user_id=? AND id=?",
        )
        .bind(f)
        .bind(Utc::now().to_rfc3339()),
        Change::Touch => sqlx::query(
            "UPDATE style_profiles SET last_used_at=?1,updated_at=?1 WHERE user_id=?2 AND id=?3",
        )
        .bind(Utc::now().to_rfc3339()),
        Change::Delete => sqlx::query("DELETE FROM style_profiles WHERE user_id=? AND id=?"),
    };
    if q.bind(user).bind(id).execute(pool).await?.rows_affected() != 1 {
        return Err(missing());
    }
    Ok(())
}

pub async fn preset(pool: &SqlitePool, user: &str, id: &str, favorite: Option<bool>) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id.chars().all(|v| v.is_alphanumeric() || "_-.".contains(v))
    {
        return Err(bad());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rs_style_preset_activity WHERE user_id=? AND preset_id<>?",
    )
    .bind(user)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if count >= 1000 {
        return Err(DbError::Invalid("内置风格标记超出限制".into()));
    }
    sqlx::query(
        "INSERT INTO rs_style_preset_activity(user_id,preset_id,favorite,last_used_at)
     VALUES(?1,?2,coalesce(?3,0),?4) ON CONFLICT(user_id,preset_id) DO UPDATE SET
     favorite=coalesce(?3,favorite),last_used_at=coalesce(?4,last_used_at)",
    )
    .bind(user)
    .bind(id)
    .bind(favorite)
    .bind(favorite.is_none().then(|| Utc::now().to_rfc3339()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
