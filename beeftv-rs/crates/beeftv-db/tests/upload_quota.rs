use beeftv_db::{
    Database, DbError,
    repo::{self, UploadSession},
};
use serde_json::json;
use sqlx::SqlitePool;

fn session(key: &str, bytes: i64) -> UploadSession {
    UploadSession {
        id: format!("s-{key}"),
        upload_key: key.to_owned(),
        request_json: json!({"size":bytes}).to_string(),
        parts_json: "{}".into(),
        resource_id: None,
    }
}

async fn totals(pool: &SqlitePool) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT coalesce(sum(bytes),0) FROM user_daily_upload_usages),
        (SELECT coalesce(sum(size),0) FROM user_upload_reservations)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn expiry_refunds_the_original_day_and_untracked_records_are_never_refunded() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let input = session("same", 100);
    repo::begin_upload_session(pool, "p", &input, true)
        .await
        .unwrap();
    sqlx::raw_sql("UPDATE user_daily_upload_usages SET day='2020-01-01',id='p:2020-01-01';
        UPDATE user_upload_reservations SET day='2020-01-01';
        INSERT INTO user_upload_reservations VALUES('unknown','p','legacy','unattributed',0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);")
        .execute(pool).await.unwrap();
    repo::begin_upload_session(pool, "p", &input, true)
        .await
        .unwrap();
    repo::begin_upload_session(pool, "p", &session("next", 200), true)
        .await
        .unwrap();
    assert_eq!(totals(pool).await, (300, 300));
    sqlx::query("UPDATE rs_upload_sessions SET last_seen=0 WHERE id='s-same'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(repo::expire_uploads(pool, "p").await.unwrap(), ["s-same"]);
    assert_eq!(totals(pool).await, (200, 200));
    let old: i64 =
        sqlx::query_scalar("SELECT bytes FROM user_daily_upload_usages WHERE day='2020-01-01'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(old, 0);
    assert!(repo::expire_uploads(pool, "p").await.unwrap().is_empty());
    assert!(
        repo::cancel_upload_session(pool, "p", "s-same")
            .await
            .is_err()
    );
    assert!(
        repo::cancel_upload_session(pool, "other", "s-next")
            .await
            .is_err()
    );
    repo::cancel_upload_session(pool, "p", "s-next")
        .await
        .unwrap();
    assert_eq!(totals(pool).await, (0, 0));
    let left: Vec<String> = sqlx::query_scalar("SELECT identity FROM user_upload_reservations")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(left, ["legacy"]);
}

#[tokio::test]
async fn stored_limit_counts_shared_bytes_once_and_other_uploads_cannot_spend_a_reservation() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    repo::put_system_setting(
        pool,
        "runtime_policy",
        r#"{"resource":{"storedFileGB":1,"dailyUploadMB":2048}}"#,
        "p",
    )
    .await
    .unwrap();
    let make = |name: &str, bytes: i64| repo::CreateResourceInput {
        id: None,
        kind: "file".into(),
        provider: "local".into(),
        object_key: name.into(),
        public_url: String::new(),
        mime_type: "application/octet-stream".into(),
        size: bytes,
        width: 0,
        height: 0,
        duration_ms: 0,
        etag: String::new(),
    };
    const MB: i64 = 1 << 20;
    for _ in 0..2 {
        repo::create_resource(pool, "p", make("p/shared", 400 * MB))
            .await
            .unwrap();
    }
    let first = session("reserved", 600 * MB);
    repo::begin_upload_session(pool, "p", &first, true)
        .await
        .unwrap();
    let too_much = repo::publish_upload(pool, "p", make("p/overflow", 24 * MB), None, true).await;
    assert!(matches!(too_much, Err(DbError::UploadQuota(_))));
    assert_eq!(totals(pool).await, (600 * MB, 600 * MB));
    repo::publish_upload(pool, "p", make("p/ok", 23 * MB), None, true)
        .await
        .unwrap();
    let receipt = repo::UploadCommit {
        key: &first.upload_key,
        source: repo::UploadSource::Session(&first.id),
        retry: None,
    };
    let saved = repo::publish_upload(pool, "p", make("p/large", 600 * MB), Some(receipt), true)
        .await
        .unwrap();
    assert_eq!(totals(pool).await, (623 * MB, 0));
    assert!(
        repo::cancel_upload_session(pool, "p", &first.id)
            .await
            .is_err()
    );
    assert!(matches!(
        repo::begin_upload_session(pool, "p", &session("over", MB), true).await,
        Err(DbError::UploadQuota(_))
    ));
    assert_eq!(
        repo::upload_session(pool, "p", &first.id)
            .await
            .unwrap()
            .resource_id
            .unwrap(),
        saved.id
    );
    assert_eq!(totals(pool).await, (623 * MB, 0));
}
