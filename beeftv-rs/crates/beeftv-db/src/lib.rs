//! 1:1 兼容原 Go 后端 `backend/internal/database` 与 `open_ai_canvas.db`。
//!
//! 关键约束：
//! - 默认文件名：`open_ai_canvas.db`
//! - WAL 模式、busy_timeout=5000ms、foreign_keys=ON、synchronous=NORMAL
//! - 单写连接池（max_connections = 1）避免并发 autosave / task 更新触发 SQLITE_BUSY
//! - 迁移台账表：`local_schema_migrations`（如实读取，绝不向新库伪造 Go 的 v59 迁移记录）

pub mod models;
pub mod repo;
mod repo_agent;
pub mod repo_assets;
pub mod repo_canvas;
pub mod repo_creation;
mod repo_bindings;
mod repo_compat;
mod repo_phase3;
mod repo_projects;
pub mod repo_project_context;
pub mod repo_project_assets;
pub mod repo_project_shots;
pub mod repo_project_workflows;
mod repo_providers;
mod repo_refs;
mod repo_resources;
mod repo_settings;
mod repo_team;
mod repo_member_sessions;
pub mod repo_team_admin;
pub mod repo_team_ai;
pub mod repo_team_canvas;
pub mod repo_team_ledger;
pub mod repo_team_media;
pub mod repo_team_projects;
pub mod repo_team_workflows;
pub mod repo_timeline;
pub mod repo_skill_context;
pub mod repo_operations;
pub mod repo_turns;
pub mod schema;

use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_DB_FILENAME: &str = "open_ai_canvas.db";
pub const CURRENT_SCHEMA_VERSION: i64 = 59;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("数据库 IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLx 错误: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("版本冲突: 期望 revision={expected}，实际 revision={actual}")]
    RevisionConflict { expected: i64, actual: i64 },
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("对话已删除，无法再写入")]
    ConversationDeleted,
    #[error("这条消息已经换了任务，不能写入原任务结果")]
    MessageTaskMismatch,
}

#[derive(Debug, Clone)]
pub struct DbConfig {
    pub data_dir: PathBuf,
    pub dsn: Option<String>,
}

impl DbConfig {
    pub fn from_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            dsn: None,
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join(DEFAULT_DB_FILENAME)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SchemaStatus {
    pub current: i64,
    pub expected: i64,
    pub ready: bool,
}

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
    data_dir: PathBuf,
}

impl Database {
    pub async fn open(config: &DbConfig) -> Result<Self, DbError> {
        std::fs::create_dir_all(&config.data_dir)?;

        let options = if let Some(dsn) = config.dsn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            SqliteConnectOptions::from_str(dsn)?
        } else {
            SqliteConnectOptions::new()
                .filename(config.db_path())
                .create_if_missing(true)
        }
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(5000));

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect_with(options)
            .await?;

        Ok(Self {
            pool,
            data_dir: config.data_dir.clone(),
        })
    }

    pub async fn open_in_memory() -> Result<Self, DbError> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        Ok(Self {
            pool,
            data_dir: PathBuf::from(":memory:"),
        })
    }

    pub async fn ensure_core_tables(&self) -> Result<(), DbError> {
        schema::ensure_core_tables(&self.pool).await
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 如实检查 `local_schema_migrations` 表的当前版本，不伪造或破坏历史台账。
    pub async fn schema_status(&self) -> Result<SchemaStatus, DbError> {
        let table_exists: Option<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'local_schema_migrations'",
        )
        .fetch_optional(&self.pool)
        .await?;

        let current = if table_exists.is_some() {
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT MAX(version) FROM local_schema_migrations",
            )
            .fetch_one(&self.pool)
            .await?
            .unwrap_or(0)
        } else {
            0
        };

        Ok(SchemaStatus {
            current,
            expected: CURRENT_SCHEMA_VERSION,
            ready: current >= CURRENT_SCHEMA_VERSION,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn old_rust_tasks_upgrade_is_idempotent_and_preserves_receipts() {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        sqlx::query("ALTER TABLE tasks DROP COLUMN client_operation_hash")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO tasks(id,user_id,status,client_operation_id,provider_request_id,created_at,updated_at) VALUES('t','u','running','op','remote','1','1')")
            .execute(db.pool()).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let row:(String,String,String,String) = sqlx::query_as("SELECT status,client_operation_id,provider_request_id,client_operation_hash FROM tasks WHERE id='t'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            row,
            (
                "running".into(),
                "op".into(),
                "remote".into(),
                String::new()
            )
        );
    }

    #[tokio::test]
    async fn core_repo_roundtrip_and_atomic_revision_conflict() {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();

        // 新库绝不伪造 v59 迁移记录
        let status = db.schema_status().await.unwrap();
        assert_eq!(status.current, 0);
        assert_eq!(status.expected, CURRENT_SCHEMA_VERSION);
        assert!(!status.ready);

        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();
        let ws2 = repo::ensure_default_workspace(db.pool()).await.unwrap();
        assert_eq!(ws.id, ws2.id);

        let canvas = repo::create_canvas_project(
            db.pool(),
            &ws.id,
            None,
            "第一集分镜画布".to_string(),
            r#"{"nodes":[]}"#.to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
        assert_eq!(canvas.revision, 1);

        let updated = repo::update_canvas_project(
            db.pool(),
            &ws.id,
            &canvas.id,
            Some("第一集分镜画布 v2".to_string()),
            None,
            Some(1),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(updated.revision, 2);

        let conflict = repo::update_canvas_project(
            db.pool(),
            &ws.id,
            &canvas.id,
            Some("过期写入".to_string()),
            None,
            Some(1),
        )
        .await;
        assert!(matches!(
            conflict,
            Err(DbError::RevisionConflict {
                expected: 1,
                actual: 2
            })
        ));
    }

    #[tokio::test]
    async fn go_v59_exact_schema_compatibility_test() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();

        // 使用原 Go GORM 真实物理表名与列名建表，模拟打开既有 v59 SQLite 数据库
        let go_v59_ddl = [
            "CREATE TABLE local_schema_migrations (version INTEGER PRIMARY KEY, name TEXT, applied_at DATETIME)",
            "INSERT INTO local_schema_migrations VALUES (59, 'go_v59_real', '2026-12-01T00:00:00Z')",
            "CREATE TABLE workspaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE projects (id TEXT PRIMARY KEY, user_id TEXT, name TEXT, type TEXT, aspect_ratio TEXT, source_type TEXT, description TEXT, folder_id TEXT, cover_resource_id TEXT, style_preset_id TEXT, style_profile_json TEXT, default_image_model TEXT, default_video_model TEXT, status TEXT, revision INTEGER, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE project_units (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, kind TEXT, title TEXT, source_text TEXT, word_count INTEGER, status TEXT, position INTEGER, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE canvas_unit_links (id TEXT PRIMARY KEY, project_id TEXT, canvas_id TEXT, unit_id TEXT, role TEXT, created_at DATETIME)",
            "CREATE TABLE canvas_projects (id TEXT PRIMARY KEY, user_id TEXT, project_id TEXT, library_folder_id TEXT, title TEXT, payload_json TEXT, revision INTEGER NOT NULL DEFAULT 1, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE canvas_snapshots (id TEXT PRIMARY KEY, canvas_id TEXT NOT NULL, user_id TEXT NOT NULL, revision INTEGER NOT NULL, title TEXT, node_count INTEGER, connection_count INTEGER, payload_bytes INTEGER, payload_json TEXT NOT NULL, reason TEXT, content_updated_at DATETIME, created_at DATETIME NOT NULL, UNIQUE(canvas_id, revision))",
            "CREATE TABLE canvas_library_folders (id TEXT PRIMARY KEY, user_id TEXT, name TEXT, cover_resource_id TEXT, deleted_at DATETIME, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE asset_folders (id TEXT PRIMARY KEY, user_id TEXT, name TEXT, name_key TEXT, position INTEGER, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE project_folders (id TEXT PRIMARY KEY, user_id TEXT, parent_id TEXT, name TEXT, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE model_channels (id TEXT PRIMARY KEY, user_id TEXT, scope TEXT, enabled INTEGER, name TEXT, public_alias TEXT, sort_order INTEGER, base_url TEXT, api_key TEXT, secret_key TEXT, api_format TEXT, concurrency_limit INTEGER, models_json TEXT, retired_models_json TEXT, headers_json TEXT, created_at DATETIME, updated_at DATETIME, deleted_at DATETIME)",
            "CREATE TABLE canvas_workflows (id TEXT PRIMARY KEY, user_id TEXT, revision INTEGER NOT NULL DEFAULT 1, name TEXT, description TEXT, definition_json TEXT, recipe_cipher TEXT, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE canvas_workflow_revisions (template_id TEXT, revision INTEGER, user_id TEXT, name TEXT, description TEXT, definition_json TEXT, recipe_cipher TEXT, PRIMARY KEY (template_id, revision))",
            "CREATE TABLE canvas_workflow_runs (id TEXT PRIMARY KEY, user_id TEXT, client_operation_id TEXT, request_hash TEXT, template_id TEXT, template_revision INTEGER, template_name TEXT, definition_json TEXT, recipe_cipher TEXT, state_json TEXT, status TEXT, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE skills (id TEXT PRIMARY KEY, owner_id TEXT, author_name TEXT, name TEXT, description TEXT, instruction TEXT, version_label TEXT, source_type TEXT, status INTEGER, source INTEGER, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE dxtv_teams (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, name TEXT NOT NULL, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE dxtv_team_users (id TEXT PRIMARY KEY, login TEXT NOT NULL UNIQUE, display_name TEXT NOT NULL, password_hash TEXT NOT NULL, active INTEGER NOT NULL, login_failures INTEGER NOT NULL DEFAULT 0, locked_until DATETIME, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE dxtv_team_user_sessions (secret_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME)",
            "CREATE TABLE dxtv_team_members (id TEXT PRIMARY KEY, team_id TEXT NOT NULL, user_id TEXT, login TEXT NOT NULL, display_name TEXT NOT NULL, password_hash TEXT NOT NULL, role TEXT NOT NULL, active INTEGER NOT NULL, login_failures INTEGER NOT NULL DEFAULT 0, locked_until DATETIME, created_at DATETIME, updated_at DATETIME, UNIQUE(team_id, login))",
            "CREATE TABLE dxtv_team_invitations (id TEXT PRIMARY KEY, team_id TEXT NOT NULL, secret_hash TEXT NOT NULL UNIQUE, role TEXT NOT NULL, expires_at DATETIME NOT NULL, used_at DATETIME, revoked_at DATETIME, created_at DATETIME)",
            "CREATE TABLE dxtv_team_point_accounts (team_id TEXT PRIMARY KEY, balance INTEGER NOT NULL, updated_at DATETIME)",
            "CREATE TABLE dxtv_team_point_events (id TEXT PRIMARY KEY, team_id TEXT NOT NULL, operation_id TEXT NOT NULL, actor_id TEXT NOT NULL, member_id TEXT, kind TEXT NOT NULL, amount INTEGER NOT NULL, note TEXT, created_at DATETIME, UNIQUE(team_id, operation_id))",
            "CREATE TABLE system_settings (key TEXT PRIMARY KEY, value_json TEXT, updated_by TEXT, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE voice_profiles (id TEXT PRIMARY KEY, user_id TEXT, name TEXT, provider TEXT, voice_key TEXT, language TEXT, timbre TEXT, sample_resource_id TEXT, compatible_models_json TEXT, status TEXT, created_at DATETIME, updated_at DATETIME)",
        ];
        for stmt in go_v59_ddl {
            sqlx::query(stmt).execute(pool).await.unwrap();
        }
        // ensure_core_tables 不会破坏原有 v59 台账
        db.ensure_core_tables().await.unwrap();
        let status = db.schema_status().await.unwrap();
        assert_eq!(status.current, 59);
        assert!(status.ready);

        let ws = repo::ensure_default_workspace(pool).await.unwrap();
        let proj = repo::create_project(
            pool,
            &ws.id,
            repo::CreateProjectInput {
                name: "越界共鸣".into(),
                project_type: "short_drama".into(),
                aspect_ratio: "16:9".into(),
                source_type: "original".into(),
                description: "测试 Go v59 项目表".into(),
                folder_id: String::new(),
                cover_resource_id: String::new(),
                style_preset_id: String::new(),
                style_profile_json: "{}".into(),
            },
        )
        .await
        .unwrap();
        let unit = repo::create_project_unit(
            pool,
            &ws.id,
            &proj.id,
            repo::CreateProjectUnitInput {
                parent_id: String::new(),
                kind: "episode".into(),
                title: "第1集".into(),
                source_text: "雨夜天台".into(),
                position: 1,
            },
        )
        .await
        .unwrap();
        assert_eq!(unit.word_count, 4);

        let folder =
            repo::create_library_folder(pool, &ws.id, "canvas", "第一季".into(), String::new(), 0)
                .await
                .unwrap();
        let asset_folder =
            repo::create_library_folder(pool, &ws.id, "asset", "角色".into(), String::new(), 1)
                .await
                .unwrap();
        assert_eq!(folder.scope, "canvas");
        assert_eq!(asset_folder.scope, "asset");

        let canvas = repo::create_canvas_project(
            pool,
            &ws.id,
            None,
            "开场画布".into(),
            r#"{"nodes":[{"id":"n1"}]}"#.into(),
            proj.id.clone(),
            folder.id.clone(),
        )
        .await
        .unwrap();
        let snap1 = repo::create_canvas_snapshot(
            pool,
            &ws.id,
            &canvas.id,
            canvas.revision,
            canvas.title.clone(),
            canvas.payload_json.clone(),
            "commit",
        )
        .await
        .unwrap();
        let v2 = repo::update_canvas_project(
            pool,
            &ws.id,
            &canvas.id,
            Some("改版".into()),
            Some(r#"{"nodes":[{"id":"n1"},{"id":"n2"}]}"#.into()),
            Some(1),
        )
        .await
        .unwrap()
        .unwrap();
        let restored = repo::restore_canvas_snapshot(pool, &ws.id, &canvas.id, &snap1.id, v2.revision)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.title, "开场画布");
        assert_eq!(restored.revision, 3);

        let ch = repo::upsert_provider_setting(
            pool,
            &ws.id,
            repo::UpsertProviderSettingInput {
                id: None,
                provider: "openai".into(),
                name: "OpenAI".into(),
                base_url: "https://api.example.invalid/v1".into(),
                api_key_encrypted: Some("enc:v1:abc".into()),
                secret_key_encrypted: None,
                default_model: "gpt-4o-mini".into(),
                extra_json: "{}".into(),
                enabled: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(ch.provider, "openai");

        // TaskOutcome 投影与引用检查
        let task = repo::create_task(
            pool,
            &ws.id,
            repo::CreateTaskInput {
                project_id: proj.id.clone(),
                client_operation_id: Some("op-1".into()),
                task_type: "text".into(),
                prompt: "测试".into(),
                operation: "script".into(),
                provider: "mock".into(),
                model: "mock-v1".into(),
                input_json: "{}".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(task.outcome.unwrap().phase, "running");

        // 软删文件夹
        assert!(repo::delete_library_folder(pool, &ws.id, "canvas", &folder.id)
            .await
            .unwrap());
    }
}
