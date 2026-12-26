//! 个人项目素材、候选和角色。写操作先锁定项目，再在同一事务校验归属、写版本和更新项目修订号。
mod candidates;
mod characters;
mod folders;
mod read;
mod turnaround;
mod write;

pub use crate::repo_team_projects::Change;
pub use candidates::{candidates, confirm, create_candidates};
pub use characters::{character, edit_character, voices};
pub use folders::{folders, mutate_folder};
pub use read::{assets, detail_in, referenced_version_in, summary_in};
pub use turnaround::{finalize_turnaround, validate_turnaround};
pub use write::{ensure_generated_project_asset, generated_entity_id, link, mutate_asset, version};

use crate::{DbError, repo_project_context as context};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};
use uuid::Uuid;

type Result<T> = std::result::Result<T, DbError>;
type JsonValue = sqlx::types::Json<Value>;

pub async fn ensure_schema(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin().await?;
    for ddl in [
        "CREATE TABLE IF NOT EXISTS project_asset_candidates(
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, unit_id TEXT DEFAULT '', shot_id TEXT DEFAULT '',
            name TEXT NOT NULL, name_key TEXT NOT NULL, category TEXT NOT NULL, status TEXT NOT NULL,
            source TEXT DEFAULT '', details_json TEXT NOT NULL DEFAULT '{}', resolved_asset_id TEXT DEFAULT '',
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
        "CREATE INDEX IF NOT EXISTS idx_project_asset_candidates_project_status_category ON project_asset_candidates(project_id,status,category)",
        "CREATE INDEX IF NOT EXISTS idx_project_asset_candidates_project_unit_status ON project_asset_candidates(project_id,unit_id,status)",
        "CREATE INDEX IF NOT EXISTS idx_project_asset_candidates_resolved_asset_id ON project_asset_candidates(resolved_asset_id)",
        "CREATE INDEX IF NOT EXISTS idx_project_asset_links_project_folder_position ON project_asset_links(project_id,folder_id,position)",
        "CREATE INDEX IF NOT EXISTS idx_project_asset_links_asset_id ON project_asset_links(asset_id)",
        "CREATE INDEX IF NOT EXISTS idx_asset_representations_task_id ON asset_representations(task_id)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_asset_representations_task_role ON asset_representations(task_id,role)",
        "CREATE INDEX IF NOT EXISTS idx_character_voice_bindings_voice_profile_id ON character_voice_bindings(voice_profile_id)",
    ] {sqlx::query(ddl).execute(&mut *tx).await?;}
    tx.commit().await?;
    Ok(())
}

fn invalid(message: &str) -> DbError {
    DbError::Invalid(message.into())
}
fn missing() -> DbError {
    DbError::NotFound("项目、素材或指定版本不存在".into())
}
fn conflict(message: &str) -> DbError {
    DbError::Conflict(message.into())
}
fn uid() -> String {
    Uuid::new_v4().to_string()
}
fn stamp() -> String {
    Utc::now().to_rfc3339()
}
fn string<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    if body[key].is_null() {
        Ok("")
    } else {
        body[key]
            .as_str()
            .map(str::trim)
            .ok_or_else(|| invalid("参数类型无效"))
    }
}
fn category(value: &str) -> Result<&str> {
    if matches!(
        value,
        "character" | "environment" | "prop" | "material" | "other"
    ) {
        Ok(value)
    } else {
        Err(invalid("不支持的素材分类"))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Filter {
    pub page: Option<i64>,
    pub page_size: Option<i64>,
    pub q: String,
    pub folder_id: Option<String>,
    pub unit_id: String,
    pub category: String,
    pub status: String,
    pub usage: String,
    pub media_type: String,
}
impl Filter {
    fn bounds(&self, cap: i64, default_size: i64) -> Result<(i64, i64, i64)> {
        let page = self.page.unwrap_or(1);
        let size = self.page_size.unwrap_or(default_size).min(cap);
        if page < 1 || size < 1 {
            return Err(invalid("分页参数必须为正整数"));
        }
        let offset = (page - 1)
            .checked_mul(size)
            .ok_or_else(|| invalid("分页参数过大"))?;
        Ok((page, size, offset))
    }
}
