use beeftv_db::{Database, repo, repo_ark_private_assets::*};

fn source<'a>(owner: &'a str, scope: &'a str, tag: &'a str) -> Source<'a> {
    Source {
        owner,
        resource: "asset",
        project: "test",
        scope,
        tag,
        legacy_group: "group",
    }
}

async fn legacy() -> Database {
    let db = Database::open_in_memory().await.unwrap();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(db.pool())
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    sqlx::raw_sql("INSERT INTO resources(id,user_id,status,kind,mime_type) VALUES('asset','a','ready','image','image/png');
        INSERT INTO ark_private_asset_bindings(id,user_id,resource_id,project_name,asset_group_id,ark_asset_id,status,error)
        VALUES('legacy','a','asset','test','group','accepted','failed','MissingParameter.Id');")
        .execute(db.pool()).await.unwrap();
    db
}

#[tokio::test]
async fn legacy_scope_switches_preserve_receipts_without_granting_other_users_access() {
    let db = legacy().await;
    let pool = db.pool();
    assert!(acquire(pool, source("b", "first", "tag")).await.is_err());
    let mut b = acquire(pool, source("a", "first", "tag")).await.unwrap();
    assert_eq!(b.id, "legacy");
    assert_eq!(b.ark_asset_id, "accepted");
    assert_eq!(b.error, "MissingParameter.Id");
    let mut stale = b.clone();
    b.status = "processing".into();
    b.sync_phase = "polling".into();
    b.error.clear();
    save(pool, &mut b).await.unwrap();
    assert!(save(pool, &mut stale).await.is_err());
    let other = acquire(pool, source("a", "second", "tag")).await.unwrap();
    assert!(other.ark_asset_id.is_empty() && other.asset_group_id.is_empty());
    let changed = acquire(pool, source("a", "first", "different-content"))
        .await
        .unwrap();
    assert!(changed.ark_asset_id.is_empty());
    let original = acquire(pool, source("a", "first", "tag")).await.unwrap();
    assert_eq!(original.ark_asset_id, "accepted");
    assert_eq!(original.status, "processing");
    sqlx::query("UPDATE resources SET status='deleted' WHERE id='asset'")
        .execute(pool)
        .await
        .unwrap();
    assert!(acquire(pool, source("a", "first", "tag")).await.is_err());
}

#[tokio::test]
async fn only_an_interrupted_preparation_with_its_own_scope_can_resume() {
    let db = legacy().await;
    let pool = db.pool();
    sqlx::raw_sql(
        "INSERT INTO tasks(id,user_id,status,stage,provider_request_id,type,error_code) VALUES
        ('review','a','running','submitting','','canvas_video',''),
        ('unknown','a','running','ark_asset_review','','canvas_video',''),
        ('provider','a','running','ark_asset_review','already-sent','canvas_video','');",
    )
    .execute(pool)
    .await
    .unwrap();
    start_review(pool, "a", "review", "scope", "request")
        .await
        .unwrap();
    assert!(
        start_review(pool, "b", "review", "scope", "request")
            .await
            .is_err()
    );
    assert!(
        start_review(pool, "a", "review", "changed", "request")
            .await
            .is_err()
    );
    assert!(
        start_review(pool, "a", "review", "scope", "other")
            .await
            .is_err()
    );
    assert!(
        start_review(pool, "a", "provider", "scope", "request")
            .await
            .is_err()
    );
    resume_reviews(pool).await.unwrap();
    let queued: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM tasks WHERE status='queued' AND error_code='RETRY_AUTHORIZED'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(queued, vec!["review"]);
    repo::requeue_interrupted_tasks(pool).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT error_code FROM tasks WHERE id='unknown'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(status, "SUBMISSION_UNKNOWN");
}
