use beeftv_db::{
    Database, DbError,
    models::TeamUserRow,
    repo::{self, TeamCreditChange},
    repo_team_admin as admin,
    repo_team_ledger::{self as ledger, LedgerError, Principal},
};
use sqlx::SqlitePool;
use tokio::time::{Duration, timeout};

async fn register(pool: &SqlitePool, login: &str, session: &str) -> TeamUserRow {
    repo::register_team_user_with_session(
        pool,
        login.into(),
        login.into(),
        "fixture-hash".into(),
        session.into(),
    )
    .await
    .unwrap()
}

fn grant<'a>(actor: &'a Principal, operation_id: &'a str) -> TeamCreditChange<'a> {
    TeamCreditChange {
        actor,
        operation_id,
        delta: 30,
        note: "grant",
        expected_balance: None,
    }
}

#[tokio::test]
async fn transfer_committed_while_writes_wait_invalidates_the_entire_old_request() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let first = register(pool, "first", "first-session").await;
    let next = register(pool, "next", "next-session").await;
    let old = Principal::account("studio", &first.id, "first-session");
    let current = Principal::account("studio", &next.id, "next-session");
    admin::set_grants(pool, &first.id, &next.id, &["points"])
        .await
        .unwrap();
    let team = repo::create_team(pool, &old, "studio".into(), 0)
        .await
        .unwrap()
        .id;
    let member = repo::list_team_members(pool, &team)
        .await
        .unwrap()
        .remove(0)
        .id;
    let (_, event) = repo::append_team_credit(pool, "studio", &team, grant(&old, "seed"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.actor_id, first.id);
    assert!(matches!(
        ledger::account(pool, &team, &current).await,
        Err(LedgerError::Forbidden)
    ));

    // Hold the database's writer while requests which already resolved the first
    // administrator's still-valid session are waiting to acquire it.
    let mut transfer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let pending = async {
        tokio::join!(
            repo::append_team_credit(pool, "studio", &team, grant(&old, "new")),
            repo::append_team_credit(pool, "studio", &team, grant(&old, "seed")),
            ledger::correct_grant(
                pool,
                &team,
                &old,
                &event.id,
                ledger::Correction {
                    operation_id: "correction".into(),
                    expected_total: 30,
                    corrected_total: 10,
                    reason: "更正".into(),
                }
            ),
            ledger::set_limit(pool, &team, &old, &member, Some(15), 0),
            ledger::resolve_generation(pool, &team, "charge", &old, "refunded", "核对"),
            repo::create_team(pool, &old, "extra".into(), 20),
        )
    };
    tokio::pin!(pending);
    assert!(
        timeout(Duration::from_millis(25), &mut pending)
            .await
            .is_err()
    );
    let cfg =
        serde_json::json!({"superAdminUserId":next.id,"grants":{(first.id.clone()):["points"]}});
    let affected =
        sqlx::query("UPDATE system_settings SET value_json=? WHERE key='team_system_permissions'")
            .bind(cfg.to_string())
            .execute(&mut *transfer)
            .await
            .unwrap()
            .rows_affected();
    assert_eq!(affected, 1);
    transfer.commit().await.unwrap();
    let (new, replay, correction, limit, resolution, initial) = pending.await;
    assert!(matches!(new, Err(DbError::Forbidden(_))));
    assert!(matches!(replay, Err(DbError::Forbidden(_))));
    assert!(matches!(initial, Err(DbError::Forbidden(_))));
    assert!(matches!(correction, Err(LedgerError::Forbidden)));
    assert!(matches!(limit, Err(LedgerError::Forbidden)));
    assert!(matches!(resolution, Err(LedgerError::Forbidden)));
    assert!(matches!(
        ledger::administration(pool, &team, &old).await,
        Err(LedgerError::Forbidden)
    ));
    assert_eq!(ledger::teams(pool, &current).await.unwrap().len(), 1);
    let (view, usage, _) = ledger::administration(pool, &team, &current).await.unwrap();
    assert_eq!(view.account.balance, 30);
    assert_eq!(view.events.len(), 1);
    assert_eq!(usage[0].limit, None);
    assert_eq!(usage[0].limit_revision, 0);
    assert_eq!(
        repo::append_team_credit(pool, "studio", &team, grant(&current, "new"))
            .await
            .unwrap()
            .unwrap()
            .0
            .credit_balance,
        60
    );
}

#[tokio::test]
async fn ledger_rechecks_session_workspace_and_current_member_role() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let owner = register(pool, "owner", "valid").await;
    let second = register(pool, "other", "other-session").await;
    let actor = Principal::account("studio", &owner.id, "valid");
    let legacy = Principal::account("studio", &owner.id, "valid")
        .require_team_admin()
        .unwrap();
    let team = repo::create_team_with_owner_and_invite(
        pool,
        "studio",
        "team".into(),
        0,
        &owner.id,
        &owner.login,
        &owner.display_name,
        None,
        Some(&actor),
    )
    .await
    .unwrap()
    .id;
    let member = repo::find_team_member_by_user(pool, &team, &owner.id)
        .await
        .unwrap()
        .unwrap();
    let other =
        repo::add_team_member_with_user(pool, &team, &second.id, &second.login, "member", "member")
            .await
            .unwrap();
    assert!(
        admin::issue_session(pool, &owner, Some(&member.id), "member-session")
            .await
            .unwrap()
    );
    let member_actor = Principal::member("studio", &member.id, "member-session");
    repo::append_team_credit(pool, "studio", &team, grant(&legacy, "seed"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ledger::member_usage(pool, &team, &member_actor)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(matches!(
        ledger::available(pool, &team, &member_actor, &other.id, 1).await,
        Err(LedgerError::Forbidden)
    ));
    sqlx::query("UPDATE dxtv_team_members SET role='viewer' WHERE id=?")
        .bind(&member.id)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        repo::append_team_credit(pool, "studio", &team, grant(&legacy, "seed")).await,
        Err(DbError::Forbidden(_))
    ));
    let usage = ledger::member_usage(pool, &team, &member_actor)
        .await
        .unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].member_id, member.id);
    let redacted = ledger::account(pool, &team, &member_actor).await.unwrap();
    assert!(redacted.events[0].actor_id.is_empty());
    assert!(redacted.events[0].note.is_empty());
    repo::delete_member_session(pool, "member-session")
        .await
        .unwrap();
    assert!(matches!(
        ledger::account(pool, &team, &member_actor).await,
        Err(LedgerError::Forbidden)
    ));

    let different_workspace = Principal::account("another", &owner.id, "valid");
    assert!(matches!(
        ledger::account(pool, &team, &different_workspace).await,
        Err(LedgerError::NotFound)
    ));
    assert!(matches!(
        repo::append_team_credit(pool, "another", &team, grant(&actor, "another")).await,
        Err(DbError::Forbidden(_))
    ));
    let mismatched = Principal::account("studio", &owner.id, "other-session");
    assert!(matches!(
        ledger::teams(pool, &mismatched).await,
        Err(LedgerError::Forbidden)
    ));
    repo::create_team_user_session(pool, &owner.id, "expired")
        .await
        .unwrap();
    sqlx::query("UPDATE dxtv_team_user_sessions SET expires_at='2000-01-01 00:00:00' WHERE secret_hash='expired'").execute(pool).await.unwrap();
    let expired = Principal::account("studio", &owner.id, "expired");
    assert!(matches!(
        repo::append_team_credit(pool, "studio", &team, grant(&expired, "late")).await,
        Err(DbError::Forbidden(_))
    ));
    repo::delete_team_user_session(pool, "valid").await.unwrap();
    assert!(matches!(
        repo::append_team_credit(pool, "studio", &team, grant(&actor, "seed")).await,
        Err(DbError::Forbidden(_))
    ));
    assert!(matches!(
        ledger::set_limit(pool, &team, &actor, &member.id, Some(10), 0).await,
        Err(LedgerError::Forbidden)
    ));
    let final_view = ledger::account(pool, &team, &Principal::local("studio"))
        .await
        .unwrap();
    assert_eq!(final_view.account.balance, 30);
    assert_eq!(final_view.events.len(), 1);
}
