//! Run through tests/run_go_migration.py with isolated databases made by the Go suite.
use beeftv_db::{
    Database, DbConfig,
    migration::{self, Kind},
    repo, repo_team_ledger as ledger,
};
use std::path::PathBuf;

#[tokio::test]
#[ignore = "requires original Go migration CLI and version-specific databases from run_go_migration.py"]
async fn go_upgrade_then_rust_restart_preserves_history_and_pending_receipts() {
    let dir =
        PathBuf::from(std::env::var_os("BEEFTV_TEST_GO_MIGRATED").expect("use run_go_migration.py"));
    for name in [
        "product-v1",
        "agent-v6",
        "product-v7",
        "preview-v9",
        "go-v58",
        "go-v59",
    ] {
        let config = DbConfig::from_data_dir(dir.join(name));
        let before = migration::inspect(&config).await.unwrap();
        assert_eq!(before.kind, Kind::GoCurrent, "{name}: {before:?}");
        assert!(before.ready);
        let mut ledger_rows = Vec::<(i64, String, String)>::new();
        for iteration in 0..2 {
            let db = Database::open(&config).await.unwrap();
            let pool = db.pool();
            let versions = || {
                sqlx::query_as::<_,(i64,String,String)>(
                "SELECT version,name,CAST(applied_at AS TEXT) FROM local_schema_migrations ORDER BY version"
            ).fetch_all(pool)
            };
            if iteration == 0 {
                ledger_rows = versions().await.unwrap();
            }
            db.ensure_core_tables().await.unwrap();
            assert_eq!(versions().await.unwrap(), ledger_rows);
            assert!(db.schema_status().await.unwrap().ready);
            let owner = repo::ensure_default_workspace(pool).await.unwrap();
            assert_eq!(owner.id, "owner", "{name}");
            if name.starts_with("go-") {
                let status = migration::hold_count(pool).await.unwrap();
                assert_eq!((status.tasks, status.charges), (2, 1));
                assert_eq!(repo::requeue_interrupted_tasks(pool).await.unwrap(), 0);
                assert!(repo::claim_next_queued_task(pool).await.unwrap().is_none());
                let old = repo::get_task(pool, "team", "running").await.unwrap().unwrap();
                assert_eq!(
                    (&old.status[..], &old.provider_request_id[..]),
                    ("running", "provider-accepted")
                );
                let canvas = repo::get_canvas_project(pool, "owner", "canvas")
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(canvas.project_id, "p");
                let charge: (String, String, i64) = sqlx::query_as(
                    "SELECT member_id,charge_id,amount FROM dxtv_team_point_events WHERE id='event'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                assert_eq!(charge, ("member".to_owned(), "charge".to_owned(), -12));
                assert_eq!(
                    ledger::account(pool, "team", &ledger::Principal::local(&owner.id))
                        .await
                        .unwrap()
                        .account
                        .balance,
                    88
                );
                let link: (String, String) = sqlx::query_as(
                    "SELECT r.object_key,r.e_tag FROM resources r
                    JOIN canvas_snapshot_resources s ON r.id=s.resource_id WHERE s.snapshot_id='snap'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                assert_eq!(link, ("owner/r.png".to_owned(), "fixture-tag".to_owned()));
            } else {
                let task = repo::get_task(pool, "owner", "task").await.unwrap().unwrap();
                assert_eq!(task.error, "historical error");
                assert_eq!(task.status, "failed");
                assert_eq!(task.result_json, r#"{"resourceId":"resource"}"#);
                let ext: (String, String) = sqlx::query_as(
                    "SELECT preview_marker,legacy_branch_payload FROM tasks WHERE id='task'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                assert_eq!(ext, ("keep".to_owned(), "branch-payload".to_owned()));
            }
            if iteration == 0 {
                repo::create_canvas_project(
                    pool,
                    "owner",
                    Some("rust-canvas".into()),
                    "新画布".into(),
                    r#"{"nodes":[],"connections":[]}"#.into(),
                    String::new(),
                    String::new(),
                )
                .await
                .unwrap();
            } else {
                assert_eq!(
                    repo::get_canvas_project(pool, "owner", "rust-canvas")
                        .await
                        .unwrap()
                        .unwrap()
                        .title,
                    "新画布"
                );
            }
            sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(pool)
                .await
                .unwrap();
            pool.close().await;
        }
    }
}
