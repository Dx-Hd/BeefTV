use beeftv_db::{
    Database, DbConfig, DbError,
    migration::{self, Kind},
    repo, repo_team_ledger as ledger,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
const GO: &str = include_str!("fixtures/go_v59_schema.sql");

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("schema-test-{}", uuid::Uuid::new_v4())))
    }
    fn config(&self) -> DbConfig {
        DbConfig::from_data_dir(&self.0)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[tokio::test]
async fn preflight_is_read_only_and_stops_corrupt_or_unsupported_writers() {
    let dir = Temp::new();
    assert_eq!(migration::inspect(&dir.config()).await.unwrap().kind, Kind::Empty);
    assert!(!dir.0.exists());
    for (prefix, sql, kind) in [
        (
            GO,
            "INSERT INTO local_schema_migrations(version,name,applied_at) VALUES(60,'future',CURRENT_TIMESTAMP)",
            Kind::Future,
        ),
        (
            GO,
            "DROP INDEX idx_tasks_user_client_op; CREATE INDEX idx_tasks_user_client_op ON tasks(client_operation_id,user_id)",
            Kind::Incomplete,
        ),
        (
            GO,
            "ALTER TABLE tasks DROP COLUMN recovery_outcome",
            Kind::Incomplete,
        ),
        (
            GO,
            "DELETE FROM local_schema_migrations WHERE version=59",
            Kind::GoLegacy,
        ),
        (
            GO,
            "DELETE FROM local_schema_migrations WHERE version=59;CREATE TABLE task_bindings(id TEXT);CREATE TABLE agent_sessions(id TEXT)",
            Kind::Ambiguous,
        ),
        (
            "",
            "CREATE TABLE local_schema_migrations(version INTEGER PRIMARY KEY,name TEXT,applied_at TEXT);INSERT INTO local_schema_migrations(version,name,applied_at) VALUES(59,'damaged','1')",
            Kind::Incomplete,
        ),
        ("", "CREATE TABLE notes(value TEXT)", Kind::Ambiguous),
    ] {
        let dir = Temp::new();
        let cfg = dir.config();
        let db = Database::open(&cfg).await.unwrap();
        sqlx::raw_sql(&format!("{prefix}\n{sql}"))
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(db.pool())
            .await
            .unwrap();
        db.pool().close().await;
        let bytes = std::fs::read(cfg.db_path()).unwrap();
        let report = migration::inspect(&cfg).await.unwrap();
        assert_eq!(report.kind, kind, "{report:?}");
        assert!(!report.ready);
        assert!(matches!(Database::open(&cfg).await, Err(DbError::Conflict(_))));
        assert_eq!(std::fs::read(cfg.db_path()).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn absent_workspace_never_assigns_an_arbitrary_owner_or_partially_writes() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(GO).execute(pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO projects(id,user_id,name) VALUES('p','first','one'),('q','second','two')",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(db.ensure_core_tables().await, Err(DbError::Conflict(_))));
    assert_eq!(sqlx::query_scalar::<_,i64>(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('rs_schema_migrations','task_bindings','rs_legacy_holds')")
        .fetch_one(pool).await.unwrap(),0);
    sqlx::query("DELETE FROM projects WHERE id='q'")
        .execute(pool)
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    assert_eq!(repo::ensure_default_workspace(pool).await.unwrap().id, "first");
    sqlx::query("UPDATE rs_schema_migrations SET version=2")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(db.migration_report().await.unwrap().kind, Kind::Future);
    assert!(db.ensure_core_tables().await.is_err());
}

#[tokio::test]
async fn old_rust_without_a_go_ledger_keeps_its_own_queue_and_repairs_columns() {
    let dir = Temp::new();
    let cfg = dir.config();
    let db = Database::open(&cfg).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    sqlx::raw_sql(
        "DROP TABLE rs_legacy_holds; DROP TABLE rs_schema_migrations;
      DROP TABLE local_schema_migrations;
      ALTER TABLE tasks DROP COLUMN client_operation_hash;
      ALTER TABLE rs_assistant_turns DROP COLUMN intent_revoked;
      INSERT INTO tasks(id,user_id,status,client_operation_id,provider_request_id,created_at,updated_at)
      VALUES ('job','u','running','op','upstream','1','1')",
    )
    .execute(db.pool())
    .await
    .unwrap();
    db.pool().close().await;
    let report = migration::inspect(&cfg).await.unwrap();
    assert_eq!(report.kind, Kind::Rust);
    assert_eq!(report.current, 0);
    let reopened = Database::open(&cfg).await.unwrap();
    reopened.ensure_core_tables().await.unwrap();
    reopened.ensure_core_tables().await.unwrap();
    let pool = reopened.pool();
    assert_eq!(migration::hold_count(pool).await.unwrap().tasks, 0);
    assert_eq!(repo::requeue_interrupted_tasks(pool).await.unwrap(), 1);
    let job = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert_eq!(job.id, "job");
    assert_eq!(job.provider_request_id, "upstream");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pragma_table_info('rs_assistant_turns') WHERE name='intent_revoked'"
        )
        .fetch_one(pool)
        .await
        .unwrap(),
        1
    );
    let status = reopened.schema_status().await.unwrap();
    assert_eq!(status.current, 0);
    assert!(!status.ready);
    pool.close().await;
}

async fn charge(pool: &sqlx::SqlitePool, team: &str, member: &str) {
    sqlx::query("INSERT INTO dxtv_team_generation_charges(id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,status,kind,model_key,resolution,duration_ms,points,points_per_second,api_cost_micros,api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
        VALUES('charge',?,?,'op','hash','canvas','node','t',1,'reserved','image','fixture','',0,12,0,0,0,1,1,3,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
        .bind(team).bind(member).execute(pool).await.unwrap();
}

#[tokio::test]
async fn go_inflight_and_unsettled_charges_are_visible_but_cannot_be_repeated() {
    let dir = Temp::new();
    let cfg = dir.config();
    let db = Database::open(&cfg).await.unwrap();
    sqlx::raw_sql(GO).execute(db.pool()).await.unwrap();
    sqlx::raw_sql("
      INSERT INTO workspaces(id,name,created_at,updated_at) VALUES ('w','历史',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
      INSERT INTO tasks(user_id,id,status,stage,type,client_operation_id,route_run,provider_request_id,input_json,result_json,created_at,updated_at)
      VALUES('w','q','queued','queued','canvas_image','operation',1,'','{}','',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
        ('w','pending','running','polling','canvas_image','waiting',1,'accepted','{}','',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
        ('team','t','succeeded','done','canvas_image','old',1,'remote','{}','{}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
        ('w','c','cancelled','cancelled','canvas_image','cancel',1,'remote','{}','',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
        ('w','retry','failed','failed','canvas_image','error',1,'remote','{}','',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
      UPDATE tasks SET provider_cancel_status='requested',provider_cancel_next_check_at='2010-01-01' WHERE id='c';
      UPDATE tasks SET error_code='PROVIDER_POLL_PENDING' WHERE id='retry';
      INSERT INTO canvas_workflow_runs(id,user_id,status,template_id,definition_json,state_json,created_at,updated_at)
        VALUES('run','w','running','tpl','{\"nodes\":[]}','{\"steps\":[]}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
      INSERT INTO dxtv_teams(id,workspace_id,name,created_at,updated_at) VALUES('team','w','legacy',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
      INSERT INTO dxtv_team_point_accounts(team_id,balance,updated_at) VALUES('team',88,CURRENT_TIMESTAMP);
      INSERT INTO dxtv_team_point_events(team_id,id,charge_id,operation_id,actor_id,kind,amount,created_at)
        VALUES('team','e','charge','generation-reserve:charge','owner','reserve',-12,CURRENT_TIMESTAMP);
      ALTER TABLE tasks ADD COLUMN unknown_preview TEXT;
      UPDATE tasks SET unknown_preview='preserve';
    ").execute(db.pool()).await.unwrap();
    charge(db.pool(), "team", "member").await;
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let totals = migration::hold_count(pool).await.unwrap();
    assert_eq!((totals.tasks, totals.workflows, totals.charges), (5, 1, 1));
    assert_eq!(repo::requeue_interrupted_tasks(pool).await.unwrap(), 0);
    assert!(repo::claim_next_queued_task(pool).await.unwrap().is_none());
    assert!(repo::claim_provider_cancellation(pool).await.unwrap().is_none());
    assert!(
        repo::workflow_runs::active_runs(pool, "w")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        repo::cancel_task(pool, "w", "pending")
            .await
            .unwrap()
            .unwrap()
            .status,
        "running"
    );
    let retry = repo::get_task(pool, "w", "retry").await.unwrap().unwrap();
    assert!(repo::requeue_task(pool, "w", &retry, true).await.is_err());
    let actor = ledger::Principal::local("w");
    assert_eq!(
        ledger::account(pool, "team", &actor)
            .await
            .unwrap()
            .account
            .balance,
        88
    );
    assert!(
        ledger::resolve_generation(pool, "team", "charge", &actor, "refunded", "核对")
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM dxtv_team_generation_charges")
            .fetch_one(pool)
            .await
            .unwrap(),
        "reserved"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM dxtv_team_point_events")
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
    let input = repo::CreateTaskInput {
        project_id: String::new(),
        client_operation_id: Some("rust-v1".into()),
        task_type: "canvas_image".into(),
        provider: String::new(),
        model: "local".into(),
        operation: "image".into(),
        prompt: "test".into(),
        input_json: "{}".into(),
    };
    let local = repo::create_task(pool, "w", input).await.unwrap();
    pool.close().await;
    let restarted = Database::open(&cfg).await.unwrap();
    restarted.ensure_core_tables().await.unwrap();
    let pool = restarted.pool();
    assert_eq!(
        repo::claim_next_queued_task(pool).await.unwrap().unwrap().id,
        local.id
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tasks WHERE unknown_preview='preserve'")
            .fetch_one(pool)
            .await
            .unwrap(),
        5
    );
    assert_eq!(migration::hold_count(pool).await.unwrap().tasks, 5);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM local_schema_migrations")
            .fetch_one(pool)
            .await
            .unwrap(),
        58
    );
    pool.close().await;
}

#[tokio::test]
async fn old_operation_and_batch_receipts_block_rebilling_within_their_owner() {
    use beeftv_db::repo_operations::{self as ops, Operation};
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(GO).execute(pool).await.unwrap();
    sqlx::raw_sql("
      INSERT INTO workspaces(id,name,created_at,updated_at) VALUES ('w','测试',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
      INSERT INTO tasks(id,user_id,status) VALUES ('t','w','succeeded'),('foreign','other','succeeded');
      INSERT INTO agent_op_records(user_id,op_id,op,payload_hash,status,result_json) VALUES
      ('w','original','canvas.generation.submit','old','succeeded','{}'),
      ('w','generation-order:go-auto-id','canvas.generation.order','c','order:submitted',
       '{\"canvasId\":\"c\",\"kind\":\"image\",\"taskIds\":[\"t\",\"foreign\"],\"nodeIds\":[\"n\"],\"targets\":[{\"prompt\":\"hidden\"}]}'),
      ('w','generation-order:pending','canvas.generation.order','c','order:pending','{\"canvasId\":\"c\"}');
      INSERT INTO dxtv_team_users(id,login,display_name,password_hash,active) VALUES ('u','member','name','unused',1);
      INSERT INTO dxtv_team_members(id,team_id,user_id,login,display_name,password_hash,role,active)
        VALUES('m','team','u','member','name','unused','member',1);
      INSERT INTO canvas_projects(id,user_id,title,payload_json,revision,created_at,updated_at)
        VALUES('c','team','测试','{}',1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
      INSERT INTO dxtv_team_point_accounts(team_id,balance) VALUES ('team',88);
    ").execute(pool).await.unwrap();
    let hash = hex::encode(Sha256::digest(b"team-upscale-batch-v1\0team\0up"));
    for id in ["batch".to_string(), format!("upscale-batch:{hash}")] {
        sqlx::query("INSERT INTO dxtv_team_generation_batches(id,team_id,member_id,operation_id,request_hash,canvas_id,points,charge_ids)
            VALUES(?1,'team','m',?1,'old','c',12,'[]')").bind(id).execute(pool).await.unwrap();
    }
    db.ensure_core_tables().await.unwrap();
    for id in ["original", "auto-id"] {
        let mut operation = Operation {
            user: "w".into(),
            id: id.into(),
            op: "canvas.generation.submit".into(),
            actor: "external".into(),
            client: "x".into(),
            label: "x".into(),
            turn: String::new(),
            hash: "new".into(),
        };
        assert!(matches!(
            ops::replay(pool, &operation).await,
            Err(DbError::Conflict(_))
        ));
        operation.user = "other".into();
        assert!(ops::replay(pool, &operation).await.unwrap().is_none());
    }
    let orders = ops::list_orders(pool, "w", "c", "submitted", 1, 10)
        .await
        .unwrap();
    assert_eq!(orders["total"], 1);
    let summary = &orders["orders"][0];
    assert_eq!(summary["taskIds"], json!(["t"]));
    assert_eq!(summary["readOnly"], true);
    assert!(!summary.to_string().contains("hidden"));
    assert_eq!(
        ops::list_orders(pool, "w", "c", "pending", 1, 10).await.unwrap()["total"],
        0
    );
    assert!(ops::order(pool, "w", "pending").await.is_err());
    assert_eq!(
        ops::list_orders(pool, "other", "c", "", 1, 10).await.unwrap()["total"],
        0
    );
    let canvas = repo::get_canvas_project(pool, "team", "c")
        .await
        .unwrap()
        .unwrap();
    for operation in ["batch", "up"] {
        let request = ledger::jobs::Submission {
            canvas: canvas.clone(),
            member: "m".into(),
            operation: operation.into(),
            digest: "new".into(),
            scene: "media".into(),
            hosted: false,
            batch: true,
            items: vec![ledger::jobs::Order {
                node: "n".into(),
                copy_of: None,
                pricing: json!({"points":12}),
                setting: "rate".into(),
                config_revision: 1,
                bind: true,
                held: false,
                task: repo::CreateTaskInput {
                    project_id: "c".into(),
                    client_operation_id: None,
                    task_type: "team_image".into(),
                    provider: "local".into(),
                    model: "fixture".into(),
                    operation: "image".into(),
                    prompt: "test".into(),
                    input_json: "{}".into(),
                },
            }],
        };
        assert!(matches!(
            ledger::jobs::submit(pool, request).await,
            Err(ledger::LedgerError::OperationConflict)
        ));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT balance FROM dxtv_team_point_accounts")
            .fetch_one(pool)
            .await
            .unwrap(),
        88
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM rs_team_jobs")
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn standalone_member_only_runs_its_own_jobs_while_authorized() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let team = repo::create_team(pool, &ledger::Principal::local("local"), "team".into(), 100)
        .await
        .unwrap()
        .id;
    let member = repo::list_team_members(pool, &team).await.unwrap()[0].id.clone();
    charge(pool, &team, &member).await;
    sqlx::query("INSERT INTO rs_team_jobs(task_id,team_id,member_id,operation_id,position,scene,request_hash,hosted,batch,bind,source_revision)
        VALUES('t',?,?,'op',0,'image','hash',0,0,1,1)").bind(&team).bind(&member).execute(pool).await.unwrap();
    let job = || ledger::jobs::execution(pool, &team, "t");
    assert!(job().await.unwrap().is_none());
    let hash = String::from("$2a$10$") + &"a".repeat(53);
    sqlx::query("UPDATE dxtv_team_members SET password_hash=? WHERE id=?")
        .bind(hash)
        .bind(&member)
        .execute(pool)
        .await
        .unwrap();
    assert!(job().await.unwrap().is_some());
    assert!(
        ledger::jobs::execution(pool, "other", "t")
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("UPDATE dxtv_team_members SET user_id='account' WHERE id=?")
        .bind(&member)
        .execute(pool)
        .await
        .unwrap();
    assert!(job().await.unwrap().is_none());
    sqlx::query(
        "INSERT INTO dxtv_team_users(id,login,display_name,password_hash,active,created_at,updated_at)
        VALUES('account','account','name','disabled',0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(job().await.unwrap().is_none());
    sqlx::query("UPDATE dxtv_team_users SET active=1")
        .execute(pool)
        .await
        .unwrap();
    assert!(job().await.unwrap().is_some());
    sqlx::query("UPDATE dxtv_team_members SET active=0")
        .execute(pool)
        .await
        .unwrap();
    assert!(job().await.unwrap().is_none());
}
