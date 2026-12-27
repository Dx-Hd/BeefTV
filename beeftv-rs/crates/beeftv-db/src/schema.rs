//! 核心表幂等建表脚本：1:1 对齐原 Go 后端 `backend/internal/database/local_schema.go` 与 `internal/model/*`。
//!
//! 关键约束：
//! - 绝不向 `local_schema_migrations` 伪造 Go 的 v59 迁移记录；新库如实保持未迁移状态，打开既有老库时原样保留历史台账。
//! - 所有表名、列名与 Go GORM 物理模型一致（如 `projects.name`、`canvas_snapshots.canvas_id`、`model_channels`、`dxtv_*` 等）。

use crate::DbError;
use sqlx::SqlitePool;

const CORE_DDL: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS local_schema_migrations (
        version INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        applied_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS workspaces (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS system_settings (
        key TEXT PRIMARY KEY,
        value_json TEXT NOT NULL DEFAULT '{}',
        updated_by TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS projects (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        name TEXT NOT NULL DEFAULT '',
        type TEXT NOT NULL DEFAULT 'short_drama',
        aspect_ratio TEXT NOT NULL DEFAULT '16:9',
        source_type TEXT NOT NULL DEFAULT 'original',
        description TEXT NOT NULL DEFAULT '',
        folder_id TEXT NOT NULL DEFAULT '',
        cover_resource_id TEXT NOT NULL DEFAULT '',
        style_preset_id TEXT NOT NULL DEFAULT '',
        style_profile_json TEXT NOT NULL DEFAULT '{}',
        default_image_model TEXT NOT NULL DEFAULT '',
        default_video_model TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'active',
        revision INTEGER NOT NULL DEFAULT 1,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_projects_user_name
        ON projects (user_id, name)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_projects_user_updated
        ON projects (user_id, updated_at)"#,
    r#"CREATE TABLE IF NOT EXISTS project_units (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        parent_id TEXT NOT NULL DEFAULT '',
        kind TEXT NOT NULL DEFAULT 'episode',
        title TEXT NOT NULL DEFAULT '',
        source_text TEXT NOT NULL DEFAULT '',
        word_count INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL DEFAULT 'active',
        position INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_project_units_project_position
        ON project_units (project_id, position)"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_unit_links (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        canvas_id TEXT NOT NULL,
        unit_id TEXT NOT NULL,
        role TEXT NOT NULL DEFAULT 'primary',
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_canvas_unit_links_unique
        ON canvas_unit_links (project_id, canvas_id, unit_id)"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_projects (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        project_id TEXT NOT NULL DEFAULT '',
        library_folder_id TEXT NOT NULL DEFAULT '',
        title TEXT NOT NULL DEFAULT '',
        payload_json TEXT NOT NULL DEFAULT '{}',
        revision INTEGER NOT NULL DEFAULT 1,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_canvas_projects_user_updated
        ON canvas_projects (user_id, updated_at)"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_snapshots (
        id TEXT PRIMARY KEY,
        canvas_id TEXT NOT NULL,
        user_id TEXT NOT NULL,
        revision INTEGER NOT NULL DEFAULT 1,
        title TEXT NOT NULL DEFAULT '',
        node_count INTEGER NOT NULL DEFAULT 0,
        connection_count INTEGER NOT NULL DEFAULT 0,
        payload_bytes INTEGER NOT NULL DEFAULT 0,
        payload_json TEXT NOT NULL DEFAULT '{}',
        reason TEXT NOT NULL DEFAULT 'auto',
        content_updated_at TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_canvas_snapshot_revision
        ON canvas_snapshots (canvas_id, revision)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_canvas_snapshot_created
        ON canvas_snapshots (canvas_id, created_at)"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_library_folders (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        name TEXT NOT NULL DEFAULT '',
        cover_resource_id TEXT NOT NULL DEFAULT '',
        deleted_at TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_canvas_library_folders_user
        ON canvas_library_folders (user_id)"#,
    r#"CREATE TABLE IF NOT EXISTS asset_folders (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        name TEXT NOT NULL DEFAULT '',
        name_key TEXT NOT NULL DEFAULT '',
        position INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_asset_folders_user_name
        ON asset_folders (user_id, name_key)"#,
    r#"CREATE TABLE IF NOT EXISTS project_folders (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        parent_id TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_project_folders_user_name
        ON project_folders (user_id, name)"#,
    r#"CREATE TABLE IF NOT EXISTS assets (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        folder_id TEXT NOT NULL DEFAULT '',
        kind TEXT NOT NULL DEFAULT '',
        category TEXT NOT NULL DEFAULT 'other',
        status TEXT NOT NULL DEFAULT 'draft',
        primary_version_id TEXT NOT NULL DEFAULT '',
        title TEXT NOT NULL DEFAULT '',
        payload_json TEXT NOT NULL DEFAULT '{}',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_assets_user_updated
        ON assets (user_id, updated_at)"#,
    r#"CREATE TABLE IF NOT EXISTS resources (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        kind TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'pending',
        provider TEXT NOT NULL DEFAULT 'local',
        endpoint TEXT NOT NULL DEFAULT '',
        bucket TEXT NOT NULL DEFAULT '',
        storage_setting_id TEXT NOT NULL DEFAULT '',
        object_key TEXT NOT NULL DEFAULT '',
        public_url TEXT NOT NULL DEFAULT '',
        mime_type TEXT NOT NULL DEFAULT '',
        size INTEGER NOT NULL DEFAULT 0,
        width INTEGER NOT NULL DEFAULT 0,
        height INTEGER NOT NULL DEFAULT 0,
        duration_ms INTEGER NOT NULL DEFAULT 0,
        e_tag TEXT NOT NULL DEFAULT '',
        playback_status TEXT NOT NULL DEFAULT 'none',
        playback_object_key TEXT NOT NULL DEFAULT '',
        playback_error TEXT NOT NULL DEFAULT '',
        upload_key TEXT,
        error TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_resources_user_created
        ON resources (user_id, created_at)"#,
    r#"CREATE TABLE IF NOT EXISTS model_channels (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        scope TEXT NOT NULL DEFAULT 'user',
        enabled INTEGER NOT NULL DEFAULT 1,
        name TEXT NOT NULL DEFAULT '',
        public_alias TEXT NOT NULL DEFAULT '',
        sort_order INTEGER NOT NULL DEFAULT 0,
        base_url TEXT NOT NULL DEFAULT '',
        api_key TEXT NOT NULL DEFAULT '',
        secret_key TEXT NOT NULL DEFAULT '',
        api_format TEXT NOT NULL DEFAULT '',
        concurrency_limit INTEGER NOT NULL DEFAULT 0,
        models_json TEXT NOT NULL DEFAULT '[]',
        retired_models_json TEXT NOT NULL DEFAULT '[]',
        headers_json TEXT NOT NULL DEFAULT '{}',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        deleted_at TEXT
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_model_channels_user_format
        ON model_channels (user_id, api_format)"#,
    r#"CREATE TABLE IF NOT EXISTS voice_profiles (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        name TEXT NOT NULL DEFAULT '',
        provider TEXT NOT NULL DEFAULT '',
        voice_key TEXT NOT NULL DEFAULT '',
        language TEXT NOT NULL DEFAULT '',
        timbre TEXT NOT NULL DEFAULT '',
        sample_resource_id TEXT NOT NULL DEFAULT '',
        compatible_models_json TEXT NOT NULL DEFAULT '[]',
        status TEXT NOT NULL DEFAULT 'active',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_voice_profiles_user_provider_key
        ON voice_profiles (user_id, provider, voice_key)"#,
    r#"CREATE TABLE IF NOT EXISTS tasks (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        project_id TEXT NOT NULL DEFAULT '',
        client_operation_id TEXT,
        client_operation_hash TEXT NOT NULL DEFAULT '',
        type TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'queued',
        stage TEXT NOT NULL DEFAULT '',
        progress INTEGER NOT NULL DEFAULT 0,
        prompt TEXT NOT NULL DEFAULT '',
        operation TEXT NOT NULL DEFAULT '',
        provider TEXT NOT NULL DEFAULT '',
        model TEXT NOT NULL DEFAULT '',
        provider_request_id TEXT NOT NULL DEFAULT '',
        input_json TEXT NOT NULL DEFAULT '{}',
        result_json TEXT NOT NULL DEFAULT '',
        text_draft TEXT NOT NULL DEFAULT '',
        error TEXT NOT NULL DEFAULT '',
        error_code TEXT NOT NULL DEFAULT '',
        attempts INTEGER NOT NULL DEFAULT 0,
        started_at TEXT,
        completed_at TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_tasks_user_created
        ON tasks (user_id, created_at)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_rs_tasks_user_operation
        ON tasks (user_id, client_operation_id)"#,
    r#"CREATE TABLE IF NOT EXISTS task_text_delta (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        task_id TEXT NOT NULL,
        sequence INTEGER NOT NULL,
        content TEXT NOT NULL DEFAULT '',
        byte_count INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        expires_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_task_text_deltas_sequence
        ON task_text_delta (task_id, sequence)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_task_text_deltas_user_created
        ON task_text_delta (user_id, created_at)"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_workflows (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        revision INTEGER NOT NULL DEFAULT 1,
        name TEXT NOT NULL DEFAULT '',
        description TEXT NOT NULL DEFAULT '',
        definition_json TEXT NOT NULL DEFAULT '{}',
        recipe_cipher TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_workflow_revisions (
        template_id TEXT NOT NULL,
        revision INTEGER NOT NULL,
        user_id TEXT NOT NULL,
        name TEXT NOT NULL DEFAULT '',
        description TEXT NOT NULL DEFAULT '',
        definition_json TEXT NOT NULL DEFAULT '{}',
        recipe_cipher TEXT NOT NULL DEFAULT '',
        PRIMARY KEY (template_id, revision)
    )"#,
    r#"CREATE TABLE IF NOT EXISTS canvas_workflow_runs (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        client_operation_id TEXT,
        request_hash TEXT NOT NULL DEFAULT '',
        template_id TEXT NOT NULL,
        template_revision INTEGER NOT NULL DEFAULT 1,
        template_name TEXT NOT NULL DEFAULT '',
        definition_json TEXT NOT NULL DEFAULT '{}',
        recipe_cipher TEXT NOT NULL DEFAULT '',
        state_json TEXT NOT NULL DEFAULT '{}',
        status TEXT NOT NULL DEFAULT 'running',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_canvas_workflow_operation
        ON canvas_workflow_runs (user_id, client_operation_id)"#,
    r#"CREATE TABLE IF NOT EXISTS skills (
        id TEXT PRIMARY KEY,
        owner_id TEXT NOT NULL,
        author_name TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL DEFAULT '',
        description TEXT NOT NULL DEFAULT '',
        instruction TEXT NOT NULL DEFAULT '',
        version_label TEXT NOT NULL DEFAULT '1.0.0',
        source_type TEXT NOT NULL DEFAULT 'local',
        status INTEGER NOT NULL DEFAULT 1,
        source INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_skills_owner_name
        ON skills (owner_id, name)"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_teams (
        id TEXT PRIMARY KEY,
        workspace_id TEXT NOT NULL,
        name TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_users (
        id TEXT PRIMARY KEY,
        login TEXT NOT NULL UNIQUE,
        display_name TEXT NOT NULL DEFAULT '',
        password_hash TEXT NOT NULL,
        active INTEGER NOT NULL DEFAULT 1,
        login_failures INTEGER NOT NULL DEFAULT 0,
        locked_until TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_user_sessions (
        secret_hash TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_dxtv_team_user_sessions_user
        ON dxtv_team_user_sessions (user_id)"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_sessions (
        secret_hash TEXT PRIMARY KEY,
        member_id TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_dxtv_team_sessions_member_id
        ON dxtv_team_sessions (member_id)"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_members (
        id TEXT PRIMARY KEY,
        team_id TEXT NOT NULL,
        user_id TEXT NOT NULL DEFAULT '',
        login TEXT NOT NULL,
        display_name TEXT NOT NULL DEFAULT '',
        password_hash TEXT NOT NULL DEFAULT '',
        role TEXT NOT NULL DEFAULT 'member',
        active INTEGER NOT NULL DEFAULT 1,
        login_failures INTEGER NOT NULL DEFAULT 0,
        locked_until TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_dxtv_team_member_login
        ON dxtv_team_members (team_id, login)"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_invitations (
        id TEXT PRIMARY KEY,
        team_id TEXT NOT NULL,
        secret_hash TEXT NOT NULL UNIQUE,
        role TEXT NOT NULL DEFAULT 'member',
        expires_at TEXT NOT NULL,
        used_at TEXT,
        revoked_at TEXT,
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_point_accounts (
        team_id TEXT PRIMARY KEY,
        balance INTEGER NOT NULL DEFAULT 0,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS dxtv_team_point_events (
        id TEXT PRIMARY KEY,
        team_id TEXT NOT NULL,
        operation_id TEXT NOT NULL,
        actor_id TEXT NOT NULL DEFAULT '',
        member_id TEXT NOT NULL DEFAULT '',
        kind TEXT NOT NULL DEFAULT 'adjust',
        amount INTEGER NOT NULL DEFAULT 0,
        note TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_dxtv_team_point_operation
        ON dxtv_team_point_events (team_id, operation_id)"#,
    // Rust 扩展辅助表（不与原 Go 既有表名冲突）
    r#"CREATE TABLE IF NOT EXISTS task_bindings (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        task_id TEXT NOT NULL,
        canvas_project_id TEXT NOT NULL DEFAULT '',
        node_id TEXT NOT NULL DEFAULT '',
        target_type TEXT NOT NULL DEFAULT 'canvas_node',
        target_field TEXT NOT NULL DEFAULT 'result',
        status TEXT NOT NULL DEFAULT 'pending',
        delivered_resource_id TEXT NOT NULL DEFAULT '',
        delivered_asset_id TEXT NOT NULL DEFAULT '',
        error TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_task_bindings_task
        ON task_bindings (user_id, task_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_task_bindings_canvas
        ON task_bindings (user_id, canvas_project_id, node_id)"#,
    r#"CREATE TABLE IF NOT EXISTS art_critiques (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        target_type TEXT NOT NULL DEFAULT 'canvas_node',
        target_id TEXT NOT NULL,
        score INTEGER NOT NULL DEFAULT 0,
        summary TEXT NOT NULL DEFAULT '',
        issues_json TEXT NOT NULL DEFAULT '[]',
        status TEXT NOT NULL DEFAULT 'reviewed',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS agent_sessions (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        title TEXT NOT NULL DEFAULT '',
        canvas_project_id TEXT NOT NULL DEFAULT '',
        provider TEXT NOT NULL DEFAULT '',
        model TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'active',
        max_budget_cents INTEGER NOT NULL DEFAULT 500,
        spent_budget_cents INTEGER NOT NULL DEFAULT 0,
        last_seq INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS agent_messages (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        role TEXT NOT NULL DEFAULT 'user',
        content TEXT NOT NULL DEFAULT '',
        cost_cents INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_agent_messages_session_seq
        ON agent_messages (session_id, seq)"#,
    r#"CREATE TABLE IF NOT EXISTS agent_proposals (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        canvas_project_id TEXT NOT NULL DEFAULT '',
        action_type TEXT NOT NULL DEFAULT '',
        summary TEXT NOT NULL DEFAULT '',
        patch_json TEXT NOT NULL DEFAULT '{}',
        status TEXT NOT NULL DEFAULT 'pending',
        result_json TEXT NOT NULL DEFAULT '',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
];

pub async fn ensure_core_tables(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // Recheck after acquiring the writer. A preflight result is not a write authorization.
    let source = crate::migration::classify(&mut tx).await?;
    source.require_supported()?;
    for ddl in CORE_DDL {
        sqlx::query(ddl).execute(&mut *tx).await?;
    }
    // 老版 Rust 空库缺少该列，Go v59 已有该字段，不回填未知的历史请求摘要。
    let has_hash: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='client_operation_hash')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_hash {
        sqlx::query("ALTER TABLE tasks ADD COLUMN client_operation_hash TEXT NOT NULL DEFAULT ''")
            .execute(&mut *tx)
            .await?;
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='rs_assistant_turns')
         AND NOT EXISTS(SELECT 1 FROM pragma_table_info('rs_assistant_turns') WHERE name='intent_revoked')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        sqlx::query("ALTER TABLE rs_assistant_turns ADD COLUMN intent_revoked INTEGER NOT NULL DEFAULT 0")
            .execute(&mut *tx)
            .await?;
    }
    crate::migration::register(&mut tx, &source).await?;
    tx.commit().await?;
    crate::repo_team_admin::ensure_schema(pool).await?;
    crate::repo_team_ledger::ensure_schema(pool).await?;
    crate::repo::ensure_task_history_schema(pool).await?;
    crate::repo::task_batches::ensure_schema(pool).await?;
    crate::repo_team_projects::ensure_schema(pool).await?;
    crate::repo_team_ledger::jobs::ensure_schema(pool).await?;
    crate::repo_team_ai::ensure_schema(pool).await?;
    crate::repo_team_workflows::ensure_schema(pool).await?;
    crate::repo_project_context::ensure_schema(pool).await?;
    crate::repo_project_shots::ensure_schema(pool).await?;
    crate::repo_project_assets::ensure_schema(pool).await?;
    crate::repo_project_workflows::ensure_schema(pool).await?;
    crate::repo_canvas::ensure_schema(pool).await?;
    crate::repo_creation::ensure_schema(pool).await?;
    crate::repo::ensure_upload_schema(pool).await?;
    crate::repo_skill_context::ensure_schema(pool).await?;
    crate::repo_styles::ensure_schema(pool).await?;
    crate::repo_prompts::ensure_schema(pool).await?;
    crate::repo_ark_private_assets::ensure_schema(pool).await?;
    crate::repo_team_art::ensure_schema(pool).await?;
    crate::repo_skill_market::ensure_schema(pool).await?;
    crate::repo_operations::ensure_schema(pool).await?;
    crate::repo_turns::ensure_schema(pool).await?;
    crate::repo_plugins::ensure_schema(pool).await?;
    Ok(())
}
