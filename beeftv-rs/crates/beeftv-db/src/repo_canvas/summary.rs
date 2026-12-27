//! Materialized library cards. In addition to regular saves, task delivery,
//! undo, team imports and restoration can all replace canvas_projects directly.
//! Triggers maintain the same projection for these writers inside their transaction.
use crate::DbError;
use sqlx::SqlitePool;

fn projection() -> String {
    // Store no prompts, inline bytes, signed query strings or arbitrary metadata.
    let safe = |key: &str, max: usize, link: bool| {
        let path = format!("n.value->>'$.metadata.{key}'");
        let prefix = if link {
            format!(
                "AND ({path} LIKE '/api/%' OR {path} LIKE '/resources/%' OR {path} LIKE 'https://%' OR {path} LIKE 'http://%')"
            )
        } else {
            String::new()
        };
        format!(
            "CASE WHEN length({path}) BETWEEN 1 AND {max} AND {path} NOT GLOB '*[?#@]*' {prefix} THEN {path} END"
        )
    };
    let storage = safe("storageKey", 512, false);
    let preview = safe("previewContent", 2048, true);
    let content = safe("content", 2048, true);
    let poster = safe("videoPreview.content", 2048, true);
    let poster_key = safe("videoPreview.storageKey", 512, false);
    let doc = "CASE WHEN json_valid(c.payload_json) THEN c.payload_json ELSE '{}' END";
    format!("INSERT INTO rs_canvas_summaries(canvas_id,user_id,revision,title,project_id,group_id,canvas_title,folder_id,created_at,updated_at,node_count,media,layout)
        SELECT c.id,c.user_id,coalesce(c.revision,1),coalesce(c.title,''),coalesce(c.project_id,''),
        coalesce(nullif(c.project_id,''),CASE WHEN json_type({doc},'$.workspaceProjectId')='text'
            THEN nullif(trim(json_extract({doc},'$.workspaceProjectId')),'') END,c.id),
        coalesce(substr(json_extract({doc},'$.canvasTitle'),1,512),''),coalesce(c.library_folder_id,''),
        coalesce(CAST(c.created_at AS TEXT),''),coalesce(CAST(c.updated_at AS TEXT),''),coalesce(json_array_length({doc},'$.nodes'),0),
        (SELECT json_group_array(json(item)) FROM (
            SELECT json_object('id',substr(n.value->>'id',1,256),'type',n.value->>'type','title',substr(n.value->>'title',1,256),
                'width',n.value->'width','height',n.value->'height',
                'position',json_object('x',coalesce(n.value->>'$.position.x',0),'y',coalesce(n.value->>'$.position.y',0)),
                'metadata',json_object('storageKey',{storage},'content',{content},'previewContent',{preview},
                    'videoPreview',json_object('storageKey',{poster_key},'content',{poster}))) item
            FROM json_each({doc},'$.nodes') n WHERE n.type='object' AND (n.value->>'type') IN ('image','video')
                AND coalesce({storage},{preview},{content},{poster_key},{poster}) IS NOT NULL LIMIT 4
        )),
        (SELECT json_group_array(json(item)) FROM (
            SELECT json_object('id',substr(n.value->>'id',1,256),'type',substr(n.value->>'type',1,128),
                'title',substr(coalesce(n.value->>'title',''),1,256),
                'width',n.value->'width','height',n.value->'height',
                'position',json_object('x',coalesce(n.value->>'$.position.x',0),'y',coalesce(n.value->>'$.position.y',0)),
                'metadata',json_object('storageKey',{storage},'videoPreview',json_object('storageKey',{poster_key}))) item
            FROM json_each({doc},'$.nodes') n WHERE n.type='object' LIMIT 16
        ))
        FROM (SELECT * FROM canvas_projects WHERE id IS NOT NULL AND id<>'' AND user_id IS NOT NULL AND user_id<>'') c")
}

pub(super) async fn install(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let p = projection();
    let replace =
        "ON CONFLICT(canvas_id) DO UPDATE SET user_id=excluded.user_id,revision=excluded.revision,
        title=excluded.title,project_id=excluded.project_id,group_id=excluded.group_id,canvas_title=excluded.canvas_title,folder_id=excluded.folder_id,
        created_at=excluded.created_at,updated_at=excluded.updated_at,
        node_count=excluded.node_count,media=excluded.media,layout=excluded.layout";
    for sql in [
        "CREATE TABLE IF NOT EXISTS rs_canvas_summaries(
            canvas_id TEXT PRIMARY KEY,user_id TEXT NOT NULL,revision INTEGER NOT NULL,node_count INTEGER NOT NULL,
            title TEXT NOT NULL,project_id TEXT NOT NULL,group_id TEXT NOT NULL,canvas_title TEXT NOT NULL,folder_id TEXT NOT NULL,created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,media TEXT NOT NULL,layout TEXT NOT NULL)".into(),
        "CREATE INDEX IF NOT EXISTS idx_rs_canvas_count ON rs_canvas_summaries(user_id,node_count DESC,canvas_id)".into(),
        "CREATE INDEX IF NOT EXISTS idx_rs_canvas_group ON rs_canvas_summaries(user_id,group_id,created_at,canvas_id)".into(),
        "CREATE INDEX IF NOT EXISTS idx_rs_canvas_recent ON rs_canvas_summaries(user_id,updated_at DESC,canvas_id)".into(),
        "CREATE INDEX IF NOT EXISTS idx_rs_canvas_title ON rs_canvas_summaries(user_id,title,canvas_id)".into(),
        format!("CREATE TRIGGER IF NOT EXISTS rs_canvas_card_create AFTER INSERT ON canvas_projects
            BEGIN {p} WHERE c.id=NEW.id {replace}; END"),
        format!("CREATE TRIGGER IF NOT EXISTS rs_canvas_card_update AFTER UPDATE ON canvas_projects
            BEGIN
                DELETE FROM rs_canvas_summaries WHERE canvas_id=OLD.id AND (NEW.id IS NOT OLD.id OR NEW.user_id IS NOT OLD.user_id);
                {p} WHERE c.id=NEW.id {replace};
            END"),
        "CREATE TRIGGER IF NOT EXISTS rs_canvas_card_delete AFTER DELETE ON canvas_projects
            BEGIN DELETE FROM rs_canvas_summaries WHERE canvas_id=OLD.id; END".into(),
        format!("{p} WHERE NOT EXISTS (SELECT 1 FROM rs_canvas_summaries s WHERE s.canvas_id=c.id AND s.user_id=c.user_id AND s.revision=coalesce(c.revision,1)) {replace}"),
    ] {
        sqlx::query(&sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
