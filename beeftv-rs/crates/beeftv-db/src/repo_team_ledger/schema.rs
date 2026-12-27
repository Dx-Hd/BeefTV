use crate::DbError;
use sqlx::SqlitePool;

/// 追加 Rust 初版缺失的列，已有 Go v59 表和旧流水原样保留。
pub async fn ensure_schema(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (table, name, definition) in [
        (
            "dxtv_team_point_events",
            "charge_id",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "dxtv_team_point_events",
            "source_event_id",
            "TEXT NOT NULL DEFAULT ''",
        ),
        ("dxtv_team_point_events", "corrected_total", "INTEGER"),
        ("tasks", "route_run", "INTEGER NOT NULL DEFAULT 0"),
        ("tasks", "beef_usage_state", "TEXT"),
        ("tasks", "beef_billing_state", "TEXT"),
    ] {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)")
                .bind(table)
                .bind(name)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            sqlx::query(&format!(
                "ALTER TABLE {table} ADD COLUMN {name} {definition}"
            ))
            .execute(&mut *tx)
            .await?;
        }
    }
    crate::repo_managed_media::ensure(&mut tx).await?;
    const DDL:&[&str]=&[
        "CREATE TABLE IF NOT EXISTS dxtv_team_member_point_limits (
            member_id TEXT PRIMARY KEY, team_id TEXT NOT NULL, point_limit INTEGER,
            revision INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS dxtv_team_generation_charges (
            id TEXT PRIMARY KEY, team_id TEXT NOT NULL, member_id TEXT NOT NULL,
            operation_id TEXT NOT NULL, request_hash TEXT NOT NULL, canvas_id TEXT NOT NULL,
            node_id TEXT NOT NULL, task_id TEXT NOT NULL, route_run INTEGER NOT NULL,
            status TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'video', model_key TEXT NOT NULL,
            resolution TEXT NOT NULL, aspect_ratio TEXT NOT NULL DEFAULT '',
            generate_audio INTEGER NOT NULL DEFAULT 0, has_mask INTEGER NOT NULL DEFAULT 0,
            transparent_background INTEGER NOT NULL DEFAULT 0, quality TEXT NOT NULL DEFAULT '',
            image_reference_key TEXT NOT NULL DEFAULT '', media_reference_snapshot TEXT NOT NULL DEFAULT '',
            media_skill_proof_hash TEXT NOT NULL DEFAULT '', media_character_proof_hash TEXT NOT NULL DEFAULT '',
            audio_voice TEXT NOT NULL DEFAULT '', audio_format TEXT NOT NULL DEFAULT '',
            audio_speed TEXT NOT NULL DEFAULT '', audio_pitch TEXT NOT NULL DEFAULT '',
            audio_volume TEXT NOT NULL DEFAULT '', text_characters INTEGER NOT NULL DEFAULT 0,
            points_per_thousand INTEGER NOT NULL DEFAULT 0, api_cost_micros_per_thousand INTEGER NOT NULL DEFAULT 0,
            duration_ms INTEGER NOT NULL, points INTEGER NOT NULL, points_per_second INTEGER NOT NULL,
            api_cost_micros INTEGER NOT NULL, api_cost_micros_per_sec INTEGER NOT NULL,
            rate_revision INTEGER NOT NULL, config_revision INTEGER NOT NULL, canvas_revision INTEGER NOT NULL,
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        )",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_dxtv_team_generation_op
            ON dxtv_team_generation_charges(team_id,operation_id)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_dxtv_team_generation_charges_task_id
            ON dxtv_team_generation_charges(task_id)",
        "CREATE INDEX IF NOT EXISTS idx_team_charge_usage
            ON dxtv_team_generation_charges(team_id,member_id,status)",
        "CREATE INDEX IF NOT EXISTS idx_team_charge_pending
            ON dxtv_team_generation_charges(team_id,status,created_at,id)",
        "CREATE INDEX IF NOT EXISTS idx_team_ledger_member
            ON dxtv_team_point_events(team_id,member_id,created_at,id)",
        "CREATE INDEX IF NOT EXISTS idx_team_ledger_source
            ON dxtv_team_point_events(team_id,source_event_id)",
        "CREATE INDEX IF NOT EXISTS idx_team_ledger_time
            ON dxtv_team_point_events(team_id,created_at,id)",
    ];
    for sql in DDL {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
