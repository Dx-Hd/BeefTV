//! 个人画布技能。版本内容取自已安装包，轮次只保存精确身份与签发时的显示名。
use crate::{Database, DbError};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;
pub mod context;
pub mod package;
pub mod publication;
pub mod scripts;
#[cfg(test)]
mod tests;

pub async fn ensure_schema(pool: &SqlitePool) -> std::result::Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (column, definition) in [
        ("author_avatar_url", "TEXT DEFAULT ''"),
        ("current_version_id", "TEXT DEFAULT ''"),
        ("content_hash", "TEXT DEFAULT ''"),
        ("is_private", "INTEGER DEFAULT 1"),
        ("file_count", "INTEGER DEFAULT 0"),
        ("total_bytes", "INTEGER DEFAULT 0"),
        ("source_url", "TEXT DEFAULT ''"),
        ("source_ref", "TEXT DEFAULT ''"),
        ("source_subdir", "TEXT DEFAULT ''"),
        ("source_commit", "TEXT DEFAULT ''"),
        ("sync_status", "TEXT DEFAULT ''"),
        ("sync_error", "TEXT DEFAULT ''"),
        ("auto_update", "INTEGER DEFAULT 0"),
        ("last_checked_at", "TEXT"),
        ("last_synced_at", "TEXT"),
        ("tag", "TEXT DEFAULT ''"),
        ("sort_weight", "INTEGER DEFAULT 0"),
        ("markdown_url", "TEXT DEFAULT ''"),
        ("showcase_media_json", "TEXT DEFAULT ''"),
        ("extra_info", "TEXT DEFAULT ''"),
        ("initial_like_count", "INTEGER DEFAULT 0"),
        ("initial_added_count", "INTEGER DEFAULT 0"),
    ] {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('skills') WHERE name=?)",
        )
        .bind(column)
        .fetch_one(&mut *tx)
        .await?;
        if !found {
            sqlx::query(&format!(
                "ALTER TABLE skills ADD COLUMN {column} {definition}"
            ))
            .execute(&mut *tx)
            .await?;
        }
    }
    for stmt in [
        "CREATE TABLE IF NOT EXISTS skill_versions (id TEXT PRIMARY KEY,skill_id TEXT,version_label TEXT,content_hash TEXT,
            entry_path TEXT,package_key TEXT,file_count INTEGER,total_bytes INTEGER,source_commit TEXT,market_release_json TEXT,created_at TEXT)",
        "CREATE TABLE IF NOT EXISTS skill_files (id TEXT PRIMARY KEY,skill_version_id TEXT,path TEXT,kind TEXT,mime_type TEXT,
            size INTEGER,sha256 TEXT,created_at TEXT)",
        "CREATE TABLE IF NOT EXISTS user_skill_states (id TEXT PRIMARY KEY,user_id TEXT,skill_id TEXT,installed_version_id TEXT,
            auto_update INTEGER,added INTEGER,liked INTEGER,created_at TEXT,updated_at TEXT)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_rs_owned_skill ON user_skill_states(user_id,skill_id)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_rs_skill_files ON skill_files(skill_version_id,path)",
        "CREATE INDEX IF NOT EXISTS idx_rs_skill_versions ON skill_versions(skill_id,created_at)",
        "CREATE TABLE IF NOT EXISTS assistant_skill_contexts (user_id TEXT,canvas_id TEXT,durable_session_id TEXT,
            scope_id TEXT NOT NULL,revision INTEGER NOT NULL,active_pins_json TEXT NOT NULL,lifecycle TEXT NOT NULL,updated_at TEXT,
            PRIMARY KEY(user_id,canvas_id,durable_session_id))",
        "CREATE TABLE IF NOT EXISTS assistant_skill_context_mutations (user_id TEXT,canvas_id TEXT,durable_session_id TEXT,
            request_id TEXT,digest TEXT NOT NULL,result_json TEXT NOT NULL,created_at TEXT,
            PRIMARY KEY(user_id,canvas_id,durable_session_id,request_id))",
        "CREATE TABLE IF NOT EXISTS rs_assistant_skill_bindings (user_id TEXT NOT NULL,turn_id TEXT NOT NULL,
            canvas_id TEXT NOT NULL,session_id TEXT NOT NULL,scope_id TEXT NOT NULL,revision INTEGER NOT NULL,
            pins_json TEXT NOT NULL,PRIMARY KEY(user_id,turn_id))",
        "CREATE TABLE IF NOT EXISTS rs_assistant_script_proposals (user_id TEXT NOT NULL,proposal_id TEXT NOT NULL,
            turn_id TEXT NOT NULL,request_hash TEXT NOT NULL,status TEXT NOT NULL,proposal_json TEXT NOT NULL,
            input_sealed TEXT NOT NULL,result_json TEXT NOT NULL DEFAULT '',created_at TEXT NOT NULL,updated_at TEXT NOT NULL,
            PRIMARY KEY(user_id,proposal_id), UNIQUE(user_id,turn_id,request_hash))",
        "CREATE TABLE IF NOT EXISTS rs_assistant_script_permissions (user_id TEXT NOT NULL,canvas_id TEXT NOT NULL,
            session_id TEXT NOT NULL,scope_id TEXT NOT NULL,digest TEXT NOT NULL,
            PRIMARY KEY(user_id,canvas_id,session_id,scope_id,digest))",
        "CREATE TABLE IF NOT EXISTS rs_skill_publish_plans (user_id TEXT NOT NULL,canvas_id TEXT NOT NULL,
            plan_id TEXT NOT NULL,payload TEXT NOT NULL,created_at TEXT NOT NULL,PRIMARY KEY(user_id,plan_id))",
        "CREATE TRIGGER IF NOT EXISTS rs_skill_session_delete AFTER DELETE ON agent_sessions BEGIN
            DELETE FROM assistant_skill_contexts WHERE user_id=OLD.user_id AND durable_session_id=OLD.id;
            DELETE FROM assistant_skill_context_mutations WHERE user_id=OLD.user_id AND durable_session_id=OLD.id;
            DELETE FROM rs_assistant_script_permissions WHERE user_id=OLD.user_id AND session_id=OLD.id;
            DELETE FROM rs_assistant_script_proposals WHERE user_id=OLD.user_id AND turn_id IN (
                SELECT turn_id FROM rs_assistant_skill_bindings WHERE user_id=OLD.user_id AND session_id=OLD.id);
            DELETE FROM rs_assistant_skill_bindings WHERE user_id=OLD.user_id AND session_id=OLD.id;
        END",
    ]{sqlx::query(stmt).execute(&mut *tx).await?;}
    tx.commit().await?;
    Ok(())
}

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub reason: &'static str,
    pub message: &'static str,
}
impl Error {
    pub fn bad(reason: &'static str, message: &'static str) -> Self {
        Self {
            status: 400,
            reason,
            message,
        }
    }
    pub fn conflict(reason: &'static str, message: &'static str) -> Self {
        Self {
            status: 409,
            reason,
            message,
        }
    }
    pub fn denied(message: &'static str) -> Self {
        Self {
            status: 403,
            reason: "scope_denied",
            message,
        }
    }
    pub fn missing() -> Self {
        Self {
            status: 404,
            reason: "not_found",
            message: "画布、会话或技能记录不存在",
        }
    }
    fn stored() -> Self {
        Self {
            status: 500,
            reason: "skill_storage_error",
            message: "读取或保存技能记录失败",
        }
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::stored()
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Default, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pin {
    pub skill_id: String,
    pub version_id: String,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub skill_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
}
impl Pin {
    pub fn same(&self, other: &Pin) -> bool {
        self.skill_id == other.skill_id
            && self.version_id == other.version_id
            && self.content_hash == other.content_hash
    }
    pub fn identity(&self) -> Value {
        json!({"skillId":self.skill_id,"versionId":self.version_id,"contentHash":self.content_hash})
    }
    pub fn parse(value: &Value) -> Result<Self> {
        let mut pin: Self = serde_json::from_value(value.clone()).map_err(|_| invalid_pin())?;
        if !valid_id(&pin.skill_id)
            || !valid_id(&pin.version_id)
            || pin.content_hash.len() != 64
            || !pin
                .content_hash
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(invalid_pin());
        }
        pin.skill_name.clear();
        pin.version.clear();
        Ok(pin)
    }
}
fn invalid_pin() -> Error {
    Error::bad("invalid_skill_pin", "技能选择必须包含技能、版本和内容摘要")
}
fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn digest(data: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(data.as_ref()))
}
fn uid() -> String {
    Uuid::new_v4().to_string()
}

async fn check_session(
    c: &mut SqliteConnection,
    user: &str,
    canvas: &str,
    session: &str,
) -> Result<()> {
    if user.trim().is_empty() || canvas.trim().is_empty() || session.trim().is_empty() {
        return Err(Error::missing());
    }
    let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_sessions s JOIN canvas_projects c ON s.canvas_project_id=c.id AND s.user_id=c.user_id
        WHERE s.user_id=? AND s.id=? AND c.id=? AND s.status='active')")
        .bind(user).bind(session).bind(canvas).fetch_one(c).await?;
    if !ok {
        return Err(Error::missing());
    }
    Ok(())
}

pub async fn turn_data(db: &Database, user: &str, turn: &str) -> Result<Value> {
    let mut tx = db.pool().begin().await?;
    scripts::expire_in(&mut tx, user, turn).await?;
    let pins: Option<String> = sqlx::query_scalar(
        "SELECT pins_json FROM rs_assistant_skill_bindings WHERE user_id=? AND turn_id=?",
    )
    .bind(user)
    .bind(turn)
    .fetch_optional(&mut *tx)
    .await?;
    let pins: Vec<Pin> =
        serde_json::from_str(pins.as_deref().unwrap_or("[]")).map_err(|_| Error::stored())?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT status,proposal_json,result_json FROM rs_assistant_script_proposals
        WHERE user_id=? AND turn_id=? ORDER BY created_at,proposal_id",
    )
    .bind(user)
    .bind(turn)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let proposals = rows
        .into_iter()
        .map(|(status, body, result)| public_proposal(&status, &body, &result))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"skills":pins,"scriptProposals":proposals}))
}
fn public_proposal(status: &str, body: &str, result: &str) -> Result<Value> {
    let mut item: Value = serde_json::from_str(body).map_err(|_| Error::stored())?;
    item["status"] = json!(status);
    if !result.is_empty() {
        item["result"] = serde_json::from_str(result).map_err(|_| Error::stored())?;
    }
    Ok(item)
}
