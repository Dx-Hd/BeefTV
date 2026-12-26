use crate::DbError;
use sqlx::SqlitePool;

// 与 Go v59 共用物理表，已存在的表和业务记录不重建。
const DDL:&[&str]=&[
    "CREATE TABLE IF NOT EXISTS project_asset_folders (
        id TEXT PRIMARY KEY,project_id TEXT NOT NULL,parent_id TEXT DEFAULT '',name TEXT NOT NULL,
        name_key TEXT NOT NULL,style TEXT DEFAULT 'glass',theme TEXT DEFAULT 'aurora',
        position INTEGER DEFAULT 0,created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_project_asset_folders_sibling_name ON project_asset_folders(project_id,parent_id,name_key)",
    "CREATE TABLE IF NOT EXISTS project_asset_links (
        id TEXT PRIMARY KEY,project_id TEXT NOT NULL,asset_id TEXT NOT NULL,folder_id TEXT DEFAULT '',
        position INTEGER DEFAULT 0,created_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_project_asset_links_unique ON project_asset_links(project_id,asset_id)",
    "CREATE TABLE IF NOT EXISTS asset_versions (
        id TEXT PRIMARY KEY,asset_id TEXT NOT NULL,version INTEGER NOT NULL,status TEXT NOT NULL,
        definition_json TEXT NOT NULL,prompt TEXT DEFAULT '',note TEXT DEFAULT '',
        created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_asset_versions_number ON asset_versions(asset_id,version)",
    "CREATE TABLE IF NOT EXISTS asset_representations (
        id TEXT PRIMARY KEY,task_id TEXT,asset_version_id TEXT NOT NULL,resource_id TEXT NOT NULL,
        media_type TEXT NOT NULL,role TEXT NOT NULL,metadata_json TEXT DEFAULT '{}',created_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_asset_representations_version_role ON asset_representations(asset_version_id,role)",
    "CREATE INDEX IF NOT EXISTS idx_asset_representations_resource_id ON asset_representations(resource_id)",
    "CREATE TABLE IF NOT EXISTS character_voice_bindings (
        id TEXT PRIMARY KEY,asset_version_id TEXT NOT NULL,voice_profile_id TEXT NOT NULL,
        instructions TEXT DEFAULT '',created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_character_voice_bindings_asset_version_id ON character_voice_bindings(asset_version_id)",
    "CREATE TABLE IF NOT EXISTS canvas_drawings (
        user_id TEXT NOT NULL,canvas_id TEXT NOT NULL,drawing_id TEXT NOT NULL,engine TEXT NOT NULL,
        revision INTEGER NOT NULL DEFAULT 1,snapshot_json TEXT NOT NULL,shape_count INTEGER,page_count INTEGER,
        preview_resource_id TEXT,render_resource_id TEXT,render_page_id TEXT,render_width INTEGER,render_height INTEGER,
        render_mime_type TEXT,render_background TEXT,render_storage_key TEXT,deleted_at TEXT,
        created_at TEXT NOT NULL,updated_at TEXT NOT NULL,PRIMARY KEY(user_id,canvas_id,drawing_id))",
    "CREATE INDEX IF NOT EXISTS idx_canvas_drawings_owner_id ON canvas_drawings(user_id,drawing_id)",
    "CREATE TABLE IF NOT EXISTS team_canvas_copy_receipts (
        id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,operation_id TEXT NOT NULL,
        request_hash TEXT NOT NULL,source_canvas_id TEXT NOT NULL,target_canvas_id TEXT NOT NULL,
        result_json TEXT NOT NULL,created_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_team_canvas_copy_operation ON team_canvas_copy_receipts(team_id,member_id,operation_id)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_team_canvas_copy_target ON team_canvas_copy_receipts(target_canvas_id)",
    "CREATE TABLE IF NOT EXISTS team_canvas_imports (
        id TEXT PRIMARY KEY,team_id TEXT NOT NULL,member_id TEXT NOT NULL,operation_id TEXT NOT NULL,
        content_hash TEXT NOT NULL,status TEXT NOT NULL,result_json TEXT NOT NULL,staging_json TEXT NOT NULL,
        created_at TEXT NOT NULL,updated_at TEXT NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_team_canvas_import_operation ON team_canvas_imports(team_id,member_id,operation_id)",
];

pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for sql in DDL {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
