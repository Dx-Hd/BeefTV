//! Team art reviews use their own durable dispatch fence. They never enter
//! the ordinary media worker or its generic billing recovery.
use crate::{DbError, repo_team_ai::ACTIVE_MEMBER_SQL, repo_team_ledger::LedgerError};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;
mod canvas;
mod delivery;
mod lifecycle;
mod receipts;
mod report;
mod reservation;
pub use canvas::{source, validate_nodes};
pub use delivery::{Delivery, apply, delivered, verification};
pub use lifecycle::{SendToken, cancel, claim, finish};
pub use receipts::{active, lookup};
pub use reservation::{reserve, validate_quote};

pub const STAGES: [&str; 9] = [
    "analyze_art_scene",
    "review_art_composition",
    "review_art_color",
    "review_art_lighting",
    "review_art_structure",
    "aggregate_art_critique",
    "ground_art_critique_issues",
    "verify_art_critique",
    "generate_art_edit_prompts",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("批改参数或阶段合同无效")]
    Invalid,
    #[error("批改阶段或所选模型不可用")]
    Mode,
    #[error("没有此团队画布的批改权限")]
    Forbidden,
    #[error("原批改调用不存在")]
    Missing,
    #[error("批改请求与原操作不一致")]
    Collision,
    #[error("素材、画布版本或报价已变化，请重新确认")]
    Changed,
    #[error("原批改调用或账务需要核对，请勿重复提交")]
    Review,
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
}
type Result<T> = std::result::Result<T, Error>;

pub struct Actor {
    pub workspace: String,
    pub team: String,
    pub member: String,
    pub session_hash: String,
}

impl Actor {
    async fn check(&self, db: &mut SqliteConnection, write: bool) -> Result<()> {
        let valid:bool=sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM dxtv_team_sessions s
            JOIN dxtv_team_members m ON s.member_id=m.id JOIN dxtv_teams t ON t.id=m.team_id
            LEFT JOIN dxtv_team_users u ON u.id=m.user_id WHERE s.secret_hash=? AND m.id=? AND m.team_id=?
            AND t.workspace_id=? AND julianday(s.expires_at)>julianday('now') AND {ACTIVE_MEMBER_SQL}
            AND (m.role IN ('admin','editor','owner','member') OR (?=0 AND m.role='viewer')))"))
            .bind(&self.session_hash).bind(&self.member).bind(&self.team).bind(&self.workspace)
            .bind(write).fetch_one(db).await?;
        if !valid {
            return Err(Error::Forbidden);
        }
        Ok(())
    }
}

pub fn digest(data: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(data.as_ref()))
}

fn go_json<T: Serialize>(value: &T) -> Result<String> {
    Ok(serde_json::to_string(value)
        .map_err(|_| Error::Invalid)?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}

fn valid(id: &str, max: usize) -> bool {
    !id.is_empty() && id.len() <= max && id.trim() == id && !id.chars().any(char::is_control)
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub operation_id: String,
    pub canvas_id: String,
    pub canvas_revision: i64,
    pub node_id: String,
    pub source_node_id: String,
    pub model_key: String,
    pub stage: String,
    pub system: String,
    pub text: String,
    pub tool: Value,
    pub max_output_tokens: i64,
}

impl Request {
    pub fn run_id(&self) -> Result<&str> {
        self.operation_id
            .strip_suffix(&format!(":{}", self.stage))
            .filter(|v| valid(v, 80))
            .ok_or(Error::Invalid)
    }
    pub fn index(&self) -> Result<usize> {
        STAGES
            .iter()
            .position(|name| *name == self.stage)
            .ok_or(Error::Invalid)
    }
    pub fn validate(&self) -> Result<()> {
        self.run_id()?;
        self.index()?;
        if !valid(&self.operation_id, 128)
            || !valid(&self.model_key, 240)
            || [&self.canvas_id, &self.node_id, &self.source_node_id]
                .iter()
                .any(|s| !valid(s, 80))
            || self.canvas_revision < 1
            || self.max_output_tokens < 1
            || self.text.trim().is_empty()
            || self.system.len() + self.text.len() + self.tool.to_string().len() > 1 << 20
        {
            return Err(Error::Invalid);
        }
        static CONTRACT: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        let contract = CONTRACT.get_or_init(|| {
            serde_json::from_str(include_str!(
                "../../../../backend/internal/team/art_critique_contract.json"
            ))
            .expect("invalid art contract")
        });
        let expected = &contract["stages"][&self.stage];
        if contract["version"] != "2026-08-v1"
            || expected["system"] != self.system
            || expected["tool"] != self.tool
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Price {
    pub rate_revision: i64,
    pub model_key: String,
    pub stage: String,
    pub points: i64,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Quote {
    pub operation_id: String,
    pub canvas_id: String,
    pub canvas_revision: i64,
    pub node_id: String,
    pub source_node_id: String,
    pub resource_id: String,
    pub content_sha256: String,
    pub config_revision: i64,
    pub pricing: Price,
    pub confirmation: String,
}

pub struct Prepared {
    pub quote: Quote,
    pub api_cost: i64,
    pub request_sha256: String,
    pub target_sha256: String,
    pub headers_sha256: String,
    pub image_bytes: i64,
    pub image_pixels: i64,
    pub request_bytes: i64,
    pub object_key: String,
    pub etag: String,
}

#[derive(Clone, FromRow)]
struct Run {
    id: String,
    team_id: String,
    member_id: String,
    client_run_id: String,
    canvas_id: String,
    canvas_revision: i64,
    node_id: String,
    source_node_id: String,
    resource_id: String,
    content_sha256: String,
    model_key: String,
    config_revision: i64,
    status: String,
    delivery_sha256: String,
    delivered_revision: i64,
}
#[derive(FromRow)]
struct Stage {
    id: String,
    team_id: String,
    member_id: String,
    run_id: String,
    name: String,
    operation_id: String,
    request_json: String,
    request_hash: String,
    request_sha256: String,
    target_sha256: String,
    headers_sha256: String,
    confirmation: String,
    rate_revision: i64,
    points: i64,
    charge_id: String,
    charge_fingerprint: String,
    task_id: String,
    state: String,
    send_token: String,
    response_json: String,
    response_sha256: String,
}

pub async fn ensure_schema(pool: &SqlitePool) -> std::result::Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for ddl in [
    "CREATE TABLE IF NOT EXISTS dxtv_team_art_critique_runs(
       id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,client_run_id TEXT NOT NULL,
       canvas_id TEXT NOT NULL,canvas_revision INTEGER NOT NULL,node_id TEXT NOT NULL,source_node_id TEXT NOT NULL,
       resource_id TEXT NOT NULL,content_sha256 TEXT NOT NULL,model_key TEXT NOT NULL,config_revision INTEGER NOT NULL,
       status TEXT NOT NULL,delivery_sha256 TEXT NOT NULL DEFAULT '',delivered_revision INTEGER NOT NULL DEFAULT 0,
       created_at DATETIME,updated_at DATETIME)",
    "CREATE TABLE IF NOT EXISTS dxtv_team_art_critique_stages(
       id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,run_id TEXT NOT NULL,name TEXT NOT NULL,
       operation_id TEXT NOT NULL,request_json TEXT NOT NULL,request_hash TEXT NOT NULL,request_sha256 TEXT NOT NULL,
       target_sha256 TEXT NOT NULL,headers_sha256 TEXT NOT NULL,confirmation TEXT NOT NULL,rate_revision INTEGER NOT NULL,
       points INTEGER NOT NULL,charge_id TEXT NOT NULL,charge_fingerprint TEXT NOT NULL,task_id TEXT NOT NULL,
       state TEXT NOT NULL,send_token TEXT NOT NULL DEFAULT '',response_json TEXT NOT NULL DEFAULT '',
       response_sha256 TEXT NOT NULL DEFAULT '',created_at DATETIME,updated_at DATETIME)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_art_run_identity ON dxtv_team_art_critique_runs(team_id,client_run_id)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_art_stage_operation ON dxtv_team_art_critique_stages(team_id,operation_id)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_art_run_stage ON dxtv_team_art_critique_stages(run_id,name)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_art_stage_charge ON dxtv_team_art_critique_stages(charge_id)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_art_stage_task ON dxtv_team_art_critique_stages(task_id)",
    "CREATE INDEX IF NOT EXISTS idx_rs_art_active ON dxtv_team_art_critique_runs(team_id,canvas_id,node_id,status)"
    ]{sqlx::query(ddl).execute(&mut *tx).await?;}
    verify_schema(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn verify_schema(db: &mut SqliteConnection) -> std::result::Result<(), DbError> {
    for (table, expected) in [
        (
            "dxtv_team_art_critique_runs",
            &[("idx_art_run_identity", "team_id,client_run_id")][..],
        ),
        (
            "dxtv_team_art_critique_stages",
            &[
                ("idx_art_stage_operation", "team_id,operation_id"),
                ("idx_art_run_stage", "run_id,name"),
                ("idx_art_stage_charge", "charge_id"),
                ("idx_art_stage_task", "task_id"),
            ][..],
        ),
    ] {
        let key: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk")
                .bind(table)
                .fetch_all(&mut *db)
                .await?;
        let indexes:Vec<(String,String)>=sqlx::query_as("SELECT i.name,
            coalesce((SELECT group_concat(name,',') FROM (SELECT name FROM pragma_index_info(i.name) ORDER BY seqno)),'')
            FROM pragma_index_list(?) i WHERE i.[unique]=1 AND i.partial=0").bind(table).fetch_all(&mut *db).await?;
        if key != ["id"]
            || !expected
                .iter()
                .all(|(name, cols)| indexes.iter().any(|(n, c)| n == name && c == cols))
        {
            return Err(DbError::Conflict(
                "美术批改回执的唯一约束不完整，请核对数据库".into(),
            ));
        }
    }
    Ok(())
}
