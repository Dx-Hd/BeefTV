use beeftv_db::{Database, repo, repo_team_admin};
use chrono::{Duration, Utc};

#[tokio::test]
async fn go_sqlite_time_formats_locks_and_late_login_are_enforced() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let p = db.pool();
    let user = repo::register_team_user_with_session(
        p,
        "go-account".into(),
        "Legacy".into(),
        "stored".into(),
        "web".into(),
    )
    .await
    .unwrap();
    let earlier = (Utc::now() - Duration::hours(1))
        .format("%Y-%m-%d %H:%M:%S%.6f")
        .to_string();
    let later = (Utc::now() + Duration::hours(1))
        .format("%Y-%m-%d %H:%M:%S%.6f%:z")
        .to_string();
    assert!(repo::login_is_locked(Some(&later)));
    assert!(repo::login_is_locked(Some("not-a-timestamp")));
    assert!(!repo::login_is_locked(Some(&earlier)));
    sqlx::query("UPDATE dxtv_team_user_sessions SET expires_at=?")
        .bind(&later)
        .execute(p)
        .await
        .unwrap();
    assert!(
        repo::resolve_team_user_by_session_hash(p, "web")
            .await
            .unwrap()
            .is_some()
    );
    for (token, expires) in [("expired", earlier.as_str()), ("invalid", "unreadable")] {
        repo::create_team_user_session(p, &user.id, token)
            .await
            .unwrap();
        sqlx::query("UPDATE dxtv_team_user_sessions SET expires_at=? WHERE secret_hash=?")
            .bind(expires)
            .bind(token)
            .execute(p)
            .await
            .unwrap();
        assert!(
            repo::resolve_team_user_by_session_hash(p, token)
                .await
                .unwrap()
                .is_none()
        );
    }
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..repo::MAX_LOGIN_FAILURES {
        let pool = p.clone();
        let copy = user.clone();
        jobs.spawn(async move {
            repo::record_login_failure(&pool, repo::LoginCredential::Account(&copy))
                .await
                .unwrap()
        });
    }
    while let Some(result) = jobs.join_next().await {
        result.unwrap();
    }
    let lock = repo::get_team_user(p, &user.id).await.unwrap().unwrap();
    assert!(repo::login_is_locked(lock.locked_until.as_deref()));
    assert!(
        !repo_team_admin::issue_session(p, &user, None, "late")
            .await
            .unwrap()
    );
    sqlx::query("UPDATE dxtv_team_users SET locked_until=?,login_failures=3")
        .bind(earlier)
        .execute(p)
        .await
        .unwrap();
    assert!(
        repo_team_admin::issue_session(p, &user, None, "fresh")
            .await
            .unwrap()
    );
    let reset = repo::get_team_user(p, &user.id).await.unwrap().unwrap();
    assert_eq!(reset.login_failures, 0);
    assert!(reset.locked_until.is_none());
    repo_team_admin::change_password(p, &user.id, "stored", "changed")
        .await
        .unwrap();
    assert!(
        !repo_team_admin::issue_session(p, &user, None, "obsolete")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn unlinked_member_is_bound_to_one_team_and_never_becomes_a_site_user() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let p = db.pool();
    let ws = repo::ensure_default_workspace(p).await.unwrap();
    let actor = beeftv_db::repo_team_ledger::Principal::local(&ws.id);
    let team = repo::create_team(p, &actor, "archive".into(), 0)
        .await
        .unwrap();
    let old_hash = format!("$2a$10${}", ".".repeat(53));
    sqlx::query("INSERT INTO dxtv_team_members(id,team_id,login,display_name,password_hash,active,role,created_at,updated_at)
              VALUES('person',?,'artist','Artist',?,1,'member',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
        .bind(&team.id).bind(&old_hash).execute(p).await.unwrap();
    assert!(
        repo::legacy_member(p, &ws.id, &team.id, "owner")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::legacy_member(p, &ws.id, "other", "artist")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::legacy_member(p, "other", &team.id, "artist")
            .await
            .unwrap()
            .is_none()
    );
    let old = repo::legacy_member(p, &ws.id, &team.id, "ARTIST")
        .await
        .unwrap()
        .unwrap();
    let created = repo::issue_legacy_member_session(p, &ws.id, &team.id, &old, "member-token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.id, "person");
    assert!(created.user_id.is_empty());
    assert!(
        repo::resolve_team_user_by_session_hash(p, "member-token")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::resolve_member_session(p, "other", "member-token")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::resolve_member_session(p, &ws.id, "member-token")
            .await
            .unwrap()
            .is_some()
    );
    sqlx::query(
        "UPDATE dxtv_team_members SET locked_until='2999-01-01 00:00:00+00:00' WHERE id='person'",
    )
    .execute(p)
    .await
    .unwrap();
    assert!(
        repo::issue_legacy_member_session(p, &ws.id, &team.id, &old, "locked")
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query(
        "UPDATE dxtv_team_members SET user_id='missing',locked_until=NULL WHERE id='person'",
    )
    .execute(p)
    .await
    .unwrap();
    assert!(
        repo::resolve_member_session(p, &ws.id, "member-token")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::legacy_member(p, &ws.id, &team.id, "artist")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::issue_legacy_member_session(p, &ws.id, &team.id, &old, "stale")
            .await
            .unwrap()
            .is_none()
    );
}
