use beeftv_db::{
    Database, DbError,
    repo_diagnostics::{Scope, read},
};

#[tokio::test]
async fn go_history_uses_instant_and_owner_and_excludes_request_bodies() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    sqlx::raw_sql("INSERT INTO tasks(id,user_id,project_id,type,status,prompt,created_at,updated_at)
           VALUES('own','alice','c','image','failed','never-export','2022-01-01 09:02:00+08:00','2022-01-01 09:02:00+08:00'),
                 ('peer','bob','c','image','failed','never-export','2022-01-01 09:02:00+08:00','2022-01-01 09:02:00+08:00');
        INSERT INTO api_call_logs (id,user_id,task_id,status,status_code,request_body,response_body,upstream_url,created_at)
           VALUES ('ok','alice','own','failed',429,'never-export','never-export','never-export','2022-01-01 09:03:00+08:00'),
                  ('old','alice','own','failed',500,'never-export','never-export','never-export','2020-01-01 09:03:00+08:00'),
                  ('foreign','bob','own','succeeded',200,'never-export','never-export','never-export','2022-01-01 09:03:00+08:00');
        INSERT INTO assistant_turns (turn_id,user_id,canvas_id,state,document,associated_task_ids,created_at,updated_at)
           VALUES('turn_a','alice','c','completed','never-export','[\"own\"]','2022-01-01 09:01:00+08:00','2022-01-01 09:01:00+08:00'),
                 ('turn_b','bob','c','completed','never-export','[\"own\"]','2022-01-01 09:01:00+08:00','2022-01-01 09:01:00+08:00');")
        .execute(pool).await.unwrap();
    let mut scope = Scope {
        task: String::new(),
        project: String::new(),
        from: "2022-01-01T01:00:00Z".to_string(),
        to: "2022-01-01T01:10:00Z".to_string(),
    };
    let report = read(pool, "alice", &scope).await.unwrap();
    for source in &report.sources {
        assert_eq!(source.status, "complete", "{}", source.key);
        if matches!(source.key, "tasks" | "assistantTurns" | "upstreamCalls") {
            assert_eq!(source.rows.len(), 1, "{}", source.key);
        }
        for row in &source.rows {
            assert!(!row.to_string().contains("never-export"));
            assert!(!row.to_string().contains("peer"));
        }
        if source.key == "upstreamCalls" {
            assert_eq!(source.rows[0]["statusCode"], 429);
        }
    }
    scope.task = "own".into();
    let report = read(pool, "alice", &scope).await.unwrap();
    let calls = report
        .sources
        .iter()
        .find(|s| s.key == "upstreamCalls")
        .unwrap();
    assert_eq!(calls.rows.len(), 2);
    assert_eq!(calls.rows[0]["id"], "old");
    assert_eq!(calls.scope, "task_history");
    assert!(matches!(
        read(pool, "bob", &scope).await,
        Err(DbError::Invalid(_))
    ));
}
