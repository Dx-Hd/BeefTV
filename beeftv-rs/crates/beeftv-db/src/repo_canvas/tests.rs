use super::{create, history, save, save_in};
use crate::{Database, DbError, models::CanvasProjectRow, repo};

async fn db_and_canvas() -> (Database, CanvasProjectRow) {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let user = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let row = repo::create_canvas_project(
        db.pool(),
        &user,
        Some("c".into()),
        "原始画布".into(),
        r#"{"nodes":[{"id":"n"}]}"#.into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();
    (db, row)
}

async fn fail_snapshot(db: &Database) {
    sqlx::query(
        "CREATE TRIGGER reject_history BEFORE INSERT ON canvas_snapshots
        BEGIN SELECT RAISE(ABORT,'history disk fault'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn history_errors_rollback_regular_create_update_and_outer_writes() {
    let (db, row) = db_and_canvas().await;
    let pool = db.pool();
    fail_snapshot(&db).await;
    let new = CanvasProjectRow {
        id: "new".into(),
        ..row.clone()
    };
    assert!(matches!(create(pool, new, true).await, Err(DbError::Sqlx(_))));
    assert!(
        repo::get_canvas_project(pool, &row.user_id, "new")
            .await
            .unwrap()
            .is_none()
    );
    for reason in ["automatic", "save", "commit", "task.bind"] {
        assert!(matches!(
            save(
                pool,
                &row.user_id,
                &row.id,
                Some("修改".into()),
                None,
                Some(1),
                reason
            )
            .await,
            Err(DbError::Sqlx(_))
        ));
        let current = repo::get_canvas_project(pool, &row.user_id, &row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.revision, 1);
        assert_eq!(current.title, row.title);
        assert_eq!(current.payload_json, row.payload_json);
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let previous: String = sqlx::query_scalar("SELECT name FROM workspaces WHERE id=?")
        .bind(&row.user_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE workspaces SET name='after' WHERE id=?")
        .bind(&row.user_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        save_in(
            &mut tx,
            &row.user_id,
            &row.id,
            None,
            Some("{}".into()),
            Some(1),
            "automatic"
        )
        .await
        .is_err()
    );
    drop(tx);
    assert_eq!(repo::ensure_default_workspace(pool).await.unwrap().name, previous);
    assert!(history(pool, &row.user_id, &row.id).await.unwrap().1.is_empty());
}

#[tokio::test]
async fn worker_delivery_cannot_bypass_snapshot_or_task_guard() {
    let (db, row) = db_and_canvas().await;
    let pool = db.pool();
    let task = repo::create_task(
        pool,
        &row.user_id,
        repo::CreateTaskInput {
            project_id: String::new(),
            client_operation_id: None,
            task_type: "image".into(),
            prompt: "scene".into(),
            operation: "generate".into(),
            provider: "local".into(),
            model: "fixture".into(),
            input_json: "{}".into(),
        },
    )
    .await
    .unwrap();
    let delivery = || {
        repo::apply_task_delivery(
            pool,
            &task,
            &row.id,
            1,
            r#"{"nodes":[{"id":"n","type":"image"}]}"#,
        )
    };
    assert!(!delivery().await.unwrap());
    repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert!(!delivery().await.unwrap());
    assert!(
        repo::checkpoint_task_delivery(pool, &task.id, "{}", "BINDING_PENDING")
            .await
            .unwrap()
    );
    fail_snapshot(&db).await;
    assert!(matches!(delivery().await, Err(DbError::Sqlx(_))));
    assert_eq!(history(pool, &row.user_id, &row.id).await.unwrap().0, 1);
    sqlx::query("DROP TRIGGER reject_history")
        .execute(pool)
        .await
        .unwrap();
    assert!(delivery().await.unwrap());
    assert!(!delivery().await.unwrap());
    let (revision, snapshots) = history(pool, &row.user_id, &row.id).await.unwrap();
    assert_eq!(revision, 2);
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].revision, 1);
}

#[tokio::test]
async fn restore_failure_and_throttling_do_not_lose_previous_revision() {
    let (db, row) = db_and_canvas().await;
    let pool = db.pool();
    let write = |rev| {
        save(
            pool,
            &row.user_id,
            &row.id,
            Some(format!("version {rev}")),
            None,
            Some(rev),
            "save",
        )
    };
    write(1).await.unwrap();
    let (_, initial) = history(pool, &row.user_id, &row.id).await.unwrap();
    let id = &initial[0].id;
    fail_snapshot(&db).await;
    write(2).await.unwrap();
    assert!(matches!(
        repo::restore_canvas_snapshot(pool, &row.user_id, &row.id, id, 3).await,
        Err(DbError::Sqlx(_))
    ));
    let current = repo::get_canvas_project(pool, &row.user_id, &row.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.title, "version 2");
    assert_eq!(current.revision, 3);
    sqlx::query("DROP TRIGGER reject_history")
        .execute(pool)
        .await
        .unwrap();
    for rev in 3..25 {
        sqlx::query("UPDATE canvas_snapshots SET created_at=datetime('now','-10 minutes')")
            .execute(pool)
            .await
            .unwrap();
        write(rev).await.unwrap();
    }
    let (version, snapshots) = history(pool, &row.user_id, &row.id).await.unwrap();
    assert_eq!(version, 25);
    assert_eq!(snapshots[0].revision, 24);
    assert_eq!(snapshots.len(), 20);
    assert!(
        repo::get_canvas_snapshot(pool, &row.user_id, &row.id, id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn references_are_owned_atomic_and_removed_with_expired_history() {
    let (db, row) = db_and_canvas().await;
    let pool = db.pool();
    let user = &row.user_id;
    for (key, owner) in [("frame", user.as_str()), ("foreign", "someone-else")] {
        repo::create_resource(
            pool,
            owner,
            repo::CreateResourceInput {
                id: Some(key.into()),
                kind: "image".into(),
                provider: "local".into(),
                object_key: key.into(),
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: 22,
                width: 3,
                height: 5,
                duration_ms: 0,
                etag: String::new(),
            },
        )
        .await
        .unwrap();
    }
    let draft = r#"{"nodes":[{"metadata":{"storageKey":"resource:frame","content":"/api/resources/frame/file",
        "referenceResourceIds":["frame","foreign","draft"]}}]}"#;
    sqlx::query("UPDATE canvas_projects SET payload_json=? WHERE id=?")
        .bind(draft)
        .bind(&row.id)
        .execute(pool)
        .await
        .unwrap();
    let update = || save(pool, user, &row.id, None, Some("{}".into()), Some(1), "automatic");
    sqlx::query(
        "CREATE TRIGGER reference_failed BEFORE INSERT ON canvas_snapshot_resources
        BEGIN SELECT RAISE(ABORT,'disk fault'); END",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(update().await, Err(DbError::Sqlx(_))));
    let (revision, items) = history(pool, user, &row.id).await.unwrap();
    assert_eq!(revision, 1);
    assert!(items.is_empty());
    sqlx::query("DROP TRIGGER reference_failed")
        .execute(pool)
        .await
        .unwrap();
    update().await.unwrap();
    let (_, items) = history(pool, user, &row.id).await.unwrap();
    let first = &items[0].id;
    let refs = sqlx::query_as::<_, (String, String)>(
        "SELECT snapshot_id,resource_id FROM canvas_snapshot_resources",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(refs, vec![(first.clone(), "frame".to_owned())]);
    assert!(matches!(
        repo::restore_canvas_snapshot(pool, user, &row.id, first, 2).await,
        Err(DbError::Conflict(_))
    ));
    assert_eq!(history(pool, user, &row.id).await.unwrap().0, 2);
    for rev in 2..=21 {
        let payload = r#"{"nodes":[{"metadata":{"storageKey":"resource:frame"}}]}"#;
        let current = save(
            pool,
            user,
            &row.id,
            Some(format!("v{rev}")),
            Some(payload.into()),
            Some(rev),
            "save",
        )
        .await
        .unwrap()
        .unwrap();
        repo::create_canvas_snapshot(
            pool,
            user,
            &row.id,
            current.revision,
            current.title,
            current.payload_json,
            "manual",
        )
        .await
        .unwrap();
    }
    let references = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM canvas_snapshot_resources").fetch_one(pool)
    };
    assert_eq!(references().await.unwrap(), 20);
    assert!(
        repo::get_canvas_snapshot(pool, user, &row.id, first)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::delete_canvas_project(pool, user, &row.id, None)
            .await
            .unwrap()
    );
    assert_eq!(references().await.unwrap(), 0);
}
