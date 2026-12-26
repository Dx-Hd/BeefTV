use beeftv_db::{Database, repo, repo_plugins::*};
use std::collections::BTreeMap;

#[tokio::test]
async fn v59_registry_switches_update_atomically_and_late_writer_is_rejected() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql("INSERT INTO plugin_platform_states(plugin_id,available) VALUES('a',0);
        INSERT INTO user_plugin_states(id,user_id,plugin_id,enabled) VALUES('1','u','a',1);
        INSERT INTO system_settings(key,value_json) VALUES('plugin_registry','[]'),('plugin_disabled_ids','[\"a\"]');")
        .execute(pool).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    assert!(!platform(pool).await.unwrap()["a"]);
    assert!(personal(pool, "u").await.unwrap().enabled["a"]);
    set_personal(pool, "u", "a", false).await.unwrap();
    report(pool, "u", "a", "1", "failed").await.unwrap();
    assert!(personal(pool, "v").await.unwrap().errors.is_empty());
    let mut switches = BTreeMap::new();
    switches.insert("a".to_owned(), true);
    let change = Change {
        expected: Some("[]"),
        next: r#"[{"id":"a"}]"#,
        actor: "owner",
        switches: &switches,
        remove: None,
        reset_errors: None,
        migrated_disabled: true,
    };
    sqlx::query("CREATE TRIGGER broken BEFORE UPDATE ON plugin_platform_states BEGIN SELECT RAISE(ABORT,'stop'); END").execute(pool).await.unwrap();
    assert!(commit(pool, Change { ..change }).await.is_err());
    assert_eq!(
        repo::get_system_setting(pool, REGISTRY)
            .await
            .unwrap()
            .as_deref(),
        Some("[]")
    );
    assert!(
        repo::get_system_setting(pool, LEGACY_DISABLED)
            .await
            .unwrap()
            .is_some()
    );
    sqlx::query("DROP TRIGGER broken")
        .execute(pool)
        .await
        .unwrap();
    commit(pool, Change { ..change }).await.unwrap();
    assert!(
        repo::get_system_setting(pool, LEGACY_DISABLED)
            .await
            .unwrap()
            .is_none()
    );
    assert!(platform(pool).await.unwrap()["a"]);
    assert!(
        commit(
            pool,
            Change {
                remove: Some("a"),
                ..change
            }
        )
        .await
        .is_err()
    );
    assert!(personal(pool, "u").await.unwrap().errors.contains_key("a"));
    commit(
        pool,
        Change {
            expected: Some(change.next),
            next: "[]",
            remove: Some("a"),
            ..change
        },
    )
    .await
    .unwrap();
    assert!(platform(pool).await.unwrap().is_empty());
    let p = personal(pool, "u").await.unwrap();
    assert!(p.enabled.is_empty() && p.errors.is_empty());
}

#[tokio::test]
async fn disabled_protocol_can_only_observe_the_bound_account_task_receipt_and_revision() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    sqlx::query("INSERT INTO tasks(id,user_id,provider_request_id,status) VALUES('t','u','','running'),('old','u','old-id','running')")
        .execute(pool).await.unwrap();
    let fingerprint = "a".repeat(64);
    assert!(
        !check_binding(pool, "u", "t", "", &fingerprint, false)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "v", "t", "", &fingerprint, true)
            .await
            .unwrap()
    );
    assert!(
        check_binding(pool, "u", "t", "", &fingerprint, true)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "u", "t", "fake", &fingerprint, false)
            .await
            .unwrap()
    );
    repo::set_task_provider_request_id(pool, "t", "receipt")
        .await
        .unwrap();
    assert!(
        check_binding(pool, "u", "t", "receipt", &fingerprint, false)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "v", "t", "receipt", &fingerprint, true)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "u", "t", "wrong", &fingerprint, true)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "u", "t", "receipt", &"b".repeat(64), true)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "u", "t", "", &fingerprint, true)
            .await
            .unwrap()
    );
    assert!(
        check_binding(pool, "u", "old", "old-id", &fingerprint, true)
            .await
            .unwrap()
    );
    assert!(
        !check_binding(pool, "u", "old", "old-id", &fingerprint, false)
            .await
            .unwrap()
    );
}
