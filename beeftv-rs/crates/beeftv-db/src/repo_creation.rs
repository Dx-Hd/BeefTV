//! 个人独立创作。会话、计划与原任务在同一工作区内持久化，沿用 Go 的表和版本字段。
use crate::{DbError, models::TaskRow, repo};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

pub mod canvas_ops;
pub mod conversations;
pub mod runs;
pub mod submissions;

type Result<T> = std::result::Result<T, DbError>;
fn invalid(message: &str) -> DbError {
    DbError::Invalid(message.to_string())
}
fn conflict(message: &str) -> DbError {
    DbError::Conflict(message.to_string())
}
fn missing() -> DbError {
    DbError::NotFound("创作记录不存在或无权访问".into())
}
fn uid() -> String {
    Uuid::new_v4().to_string()
}
fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("").trim()
}
fn json_text(value: &Value) -> String {
    let mut v = value.clone();
    v.sort_all_objects();
    v.to_string()
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
fn digest(data: &str) -> String {
    hex::encode(Sha256::digest(data.as_bytes()))
}
fn hash(value: &Value) -> String {
    digest(&json_text(value))
}
fn sensitive(key: &str) -> bool {
    matches!(
        key.trim()
            .to_ascii_lowercase()
            .replace(['-', '_'], "")
            .as_str(),
        "apikey"
            | "xapikey"
            | "xgoogapikey"
            | "authorization"
            | "cookie"
            | "setcookie"
            | "password"
            | "secret"
            | "secretkey"
            | "clientsecret"
            | "accesstoken"
            | "refreshtoken"
            | "token"
            | "credential"
            | "credentials"
            | "privatekey"
    )
}
fn signed(text: &str) -> bool {
    let s = text.to_ascii_lowercase();
    [
        "x-amz-signature=",
        "x-tos-signature=",
        "x-goog-signature=",
        "?api_key=",
        "&api_key=",
        "?access_token=",
        "&access_token=",
        "?apikey=",
        "&apikey=",
    ]
    .iter()
    .any(|k| s.contains(k))
}
fn validate_json(v: &Value) -> Result<()> {
    fn safe(v: &Value) -> bool {
        match v {
            Value::Object(map) => map.iter().all(|(k, item)| {
                (item.is_null()
                    || item == ""
                    || (!sensitive(k)
                        && !matches!(k.to_ascii_lowercase().as_str(), "headers" | "baseurl")))
                    && safe(item)
            }),
            Value::Array(arr) => arr.iter().all(safe),
            Value::String(s) => {
                !s.trim_start().to_ascii_lowercase().starts_with("data:") && !signed(s)
            }
            _ => true,
        }
    }
    if v.to_string().len() > 1 << 20 || !safe(v) {
        return Err(invalid("创作记录超过限制或包含密钥、内嵌媒体或临时链接"));
    }
    Ok(())
}

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for ddl in [
        "CREATE TABLE IF NOT EXISTS creation_conversations (
         user_id TEXT NOT NULL,conversation_id TEXT NOT NULL,revision INTEGER NOT NULL,document TEXT NOT NULL,
         deleted INTEGER NOT NULL DEFAULT 0,import_operation_id TEXT,import_hash TEXT,created_at TEXT,updated_at TEXT,
         PRIMARY KEY(user_id,conversation_id))",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_creation_conversations_user_import ON creation_conversations(user_id,import_operation_id)
         WHERE import_operation_id IS NOT NULL AND import_operation_id!=''",
        "CREATE INDEX IF NOT EXISTS idx_creation_conversations_user_updated ON creation_conversations(user_id,updated_at)",
        "CREATE TABLE IF NOT EXISTS creation_runs(
         id TEXT PRIMARY KEY,user_id TEXT NOT NULL,client_key TEXT NOT NULL,create_hash TEXT NOT NULL,canvas_id TEXT NOT NULL DEFAULT '',
         revision INTEGER NOT NULL,execution_epoch INTEGER NOT NULL DEFAULT 0,execution_owner TEXT NOT NULL DEFAULT '',lease_expires_at TEXT,
         status TEXT NOT NULL,state_json TEXT NOT NULL,approved_proposal_version INTEGER NOT NULL DEFAULT 0,
         approved_proposal_hash TEXT NOT NULL DEFAULT '',approved_operations_json TEXT NOT NULL DEFAULT '',
         approved_canvas_json TEXT NOT NULL DEFAULT '',approved_at TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_creation_client ON creation_runs(user_id,client_key)",
        "CREATE INDEX IF NOT EXISTS idx_creation_runs_user_id ON creation_runs(user_id)",
        "CREATE TABLE IF NOT EXISTS creation_submissions(
         id TEXT PRIMARY KEY,user_id TEXT NOT NULL,run_id TEXT NOT NULL,item_key TEXT NOT NULL,proposal_version INTEGER NOT NULL,
         proposal_hash TEXT NOT NULL,request_json TEXT NOT NULL,request_hash TEXT NOT NULL,execution_json TEXT NOT NULL,
         config_signature TEXT NOT NULL,approved_at TEXT,revoked_at TEXT,task_id TEXT,created_at TEXT,updated_at TEXT)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_creation_item ON creation_submissions(run_id,item_key)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_creation_submissions_task_id ON creation_submissions(task_id)",
        "CREATE INDEX IF NOT EXISTS idx_creation_submissions_user_id ON creation_submissions(user_id)"
    ]{sqlx::query(ddl).execute(&mut *tx).await?;}
    if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='creation_submission_id')")
        .fetch_one(&mut *tx).await?{
        sqlx::query("ALTER TABLE tasks ADD COLUMN creation_submission_id TEXT").execute(&mut *tx).await?;
    }
    sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_creation_submission_id ON tasks(creation_submission_id)").execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
