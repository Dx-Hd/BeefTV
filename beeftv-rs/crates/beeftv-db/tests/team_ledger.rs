use beeftv_db::{
    Database, repo,
    repo_team_ledger::{self as ledger, LedgerError},
};
use serde_json::{Value, json};

struct Fixture {
    db: Database,
    actor: ledger::Principal,
    team: String,
    member: String,
}

impl Fixture {
    async fn new() -> Self {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        ledger::ensure_schema(db.pool()).await.unwrap();
        let actor = ledger::Principal::local("workspace");
        let team = repo::create_team(db.pool(), &actor, "试验组".into(), 100)
            .await
            .unwrap()
            .id;
        let member = repo::list_team_members(db.pool(), &team).await.unwrap()[0]
            .id
            .clone();
        repo::create_canvas_project(
            db.pool(),
            &team,
            Some("scene".into()),
            "片头".into(),
            "{}".into(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
        Self { db, actor, team, member }
    }

    async fn reserve(&self, id: &str, kind: &str, task_status: &str) -> Result<(), LedgerError> {
        let mut tx = self.db.pool().begin_with("BEGIN IMMEDIATE").await?;
        ledger::check_budget(&mut tx, &self.team, &self.member, 10).await?;
        sqlx::query(
            "INSERT INTO tasks(id,user_id,project_id,type,status,provider_request_id,route_run,started_at,input_json,created_at,updated_at)
             VALUES (?,?,'scene',?,?,'accepted',2,'2026-01-02','private-fixture-input','2026-01-02','2026-01-02')",
        ).bind(id).bind(&self.team).bind(kind).bind(task_status).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO dxtv_team_generation_charges
             (id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,
              status,kind,model_key,resolution,duration_ms,points,points_per_second,api_cost_micros,
              api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
             VALUES(?,?,?,?,'private-fixture-hash','scene','shot',?,2,'reserved',?,'studio::movie','720p',
               2000,10,5,0,0,2,3,4,'2026-01-02T12:00:00Z','2026-01-02T12:00:00Z')",
        ).bind(id).bind(&self.team).bind(&self.member).bind(id).bind(id).bind(kind).execute(&mut *tx).await?;
        sqlx::query("UPDATE dxtv_team_point_accounts SET balance=balance-10 WHERE team_id=?")
            .bind(&self.team)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO dxtv_team_point_events(id,team_id,operation_id,actor_id,member_id,charge_id,kind,amount,created_at)
             VALUES (?,?,?,?,?,?,'reserve',-10,'2026-01-02T12:00:00Z')",
        ).bind(id).bind(&self.team).bind(id).bind(&self.member).bind(&self.member).bind(id)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn costs(&self) -> Value {
        let filter=serde_json::from_value(json!({"memberId":self.member,"from":"2026-01-02T12:00:00Z","until":"2026-01-03T00:00:00Z"})).unwrap();
        json!(
            ledger::generation_costs(self.db.pool(), &self.team, &self.actor, filter)
                .await
                .unwrap()
        )
    }
}

#[tokio::test]
async fn concurrent_team_polling_observes_one_consistent_settlement() {
    use ledger::jobs::{Lookup, ensure_schema, snapshot};

    let f = Fixture::new().await;
    let pool = f.db.pool();
    ensure_schema(pool).await.unwrap();
    f.reserve("draft", "text", "running").await.unwrap();
    sqlx::query("INSERT INTO rs_team_jobs(task_id,team_id,member_id,operation_id,position,scene,request_hash,hosted,batch,bind,source_revision)
        VALUES('draft',?,?,'write',0,'text','test',0,0,0,1)")
        .bind(&f.team).bind(&f.member).execute(pool).await.unwrap();

    let before = snapshot(pool, &f.team, Lookup::Task("draft"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.task.status, "running");
    assert_eq!(before.job.charge().unwrap()["status"], "reserved");
    // 模拟 worker 已交付、还没执行独立对账的窗口，同时从两种入口轮询。
    let (by_op, finished, by_charge) = tokio::join!(
        snapshot(pool, &f.team, Lookup::Operation("write")),
        repo::complete_task_succeeded(pool, "draft", r#"{"text":"ok"}"#, ""),
        snapshot(pool, &f.team, Lookup::Charge("draft")),
    );
    assert!(finished.unwrap());
    for read in [by_op, by_charge] {
        let row = read.unwrap().unwrap();
        let charge = row.job.charge().unwrap();
        assert!(matches!(
            (row.task.status.as_str(), charge["status"].as_str()),
            ("running", Some("reserved")) | ("succeeded", Some("settled"))
        ));
    }
    for key in [
        Lookup::Task("draft"),
        Lookup::Operation("write"),
        Lookup::Charge("draft"),
    ] {
        let row = snapshot(pool, &f.team, key).await.unwrap().unwrap();
        assert_eq!(row.task.status, "succeeded");
        assert_eq!(row.job.charge().unwrap()["status"], "settled");
        assert_eq!(row.canvas_revision, Some(1));
    }
    assert!(
        snapshot(pool, "other", Lookup::Task("draft"))
            .await
            .unwrap()
            .is_none()
    );
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dxtv_team_point_events WHERE team_id=? AND charge_id='draft' AND kind='settled'"
    ).bind(&f.team).fetch_one(pool).await.unwrap();
    assert_eq!(events, 1);
    let budget = ledger::available(pool, &f.team, &f.actor, &f.member, 10)
        .await
        .unwrap();
    assert_eq!(budget.team_balance, 90);
}

#[tokio::test]
async fn competing_reservations_cannot_overspend_and_a_refund_is_applied_once() {
    let f = Fixture::new().await;
    let pool = f.db.pool();
    ledger::set_limit(pool, &f.team, &f.actor, &f.member, Some(15), 0)
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        f.reserve("first", "image", "failed"),
        f.reserve("second", "image", "failed")
    );
    assert!(matches!(
        (&a, &b),
        (Ok(()), Err(LedgerError::Quota)) | (Err(LedgerError::Quota), Ok(()))
    ));
    let budget = ledger::available(pool, &f.team, &f.actor, &f.member, 100)
        .await
        .unwrap();
    assert_eq!(budget.shortage, Some("both"));
    assert_eq!(budget.member_remaining, Some(5));
    assert_eq!(budget.team_balance, 90);
    let list = f.costs().await;
    let id = list[0]["charge"]["id"].as_str().unwrap();
    assert_eq!(list[0]["reviewable"], true);
    assert_eq!(list[0]["apiCostMicros"], 0);
    assert!(!list.to_string().contains("private-fixture"));
    let refund =
        || ledger::resolve_generation(pool, &f.team, id, &f.actor, "refunded", "未收到结果");
    let (first, retry) = tokio::join!(refund(), refund());
    assert!(first.is_ok() && retry.is_ok());
    assert!(matches!(
        ledger::resolve_generation(pool, &f.team, id, &f.actor, "settled", "改为结算").await,
        Err(LedgerError::OperationConflict)
    ));
    let budget = ledger::available(pool, &f.team, &f.actor, &f.member, 10)
        .await
        .unwrap();
    assert_eq!(budget.team_balance, 100);
    assert_eq!(budget.member_remaining, Some(15));
    let history = ledger::ledger(
        pool,
        &f.actor,
        &f.team,
        ledger::LedgerFilter {
            kind: "refunded".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let page = json!(history);
    assert_eq!(page["total"], 1);
    let item = &page["items"][0];
    assert_eq!(item["canvasTitle"], "片头");
    assert_eq!(item["canvasAvailable"], true);
    assert_eq!(item["nodeId"], "shot");
    assert_eq!(item["taskStatus"], "failed");
    assert_eq!(item["chargePoints"], 10);
    assert_eq!(item["balanceAfter"], 100);
    assert_eq!(item["balanceBefore"], 90);
}

#[tokio::test]
async fn costs_and_settlement_require_matching_final_evidence() {
    let f = Fixture::new().await;
    let pool = f.db.pool();
    for (id, kind, status) in [
        ("completed", "video", "succeeded"),
        ("manual", "audio", "failed"),
        ("pending", "image", "failed"),
        ("art", "art-critique", "failed"),
        ("text", "text", "failed"),
        ("old", "image", "failed"),
        ("live", "video", "running"),
        ("refund", "upscale", "failed"),
    ] {
        f.reserve(id, kind, status).await.unwrap();
    }
    sqlx::query("UPDATE tasks SET beef_billing_state='precharged' WHERE id='pending'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks SET route_run=3 WHERE id='old'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks SET beef_billing_state='refunded' WHERE id='refund'")
        .execute(pool)
        .await
        .unwrap();
    let list = f.costs().await;
    let find = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|v| v["charge"]["id"] == id)
            .unwrap()
    };
    assert!(find("text")["apiCostMicros"].is_null());
    assert_eq!(find("art")["apiCostMicros"], 0);
    assert!(find("art")["apiCostMicrosPerSecond"].is_null());
    for id in ["pending", "old", "live", "art"] {
        assert_eq!(find(id)["reviewable"], false);
        assert!(matches!(
            ledger::resolve_generation(pool, &f.team, id, &f.actor, "settled", "核对").await,
            Err(LedgerError::Review)
        ));
    }
    ledger::resolve_generation(pool, &f.team, "manual", &f.actor, "settled", "确认交付")
        .await
        .unwrap();
    let view = ledger::account(pool, &f.team, &f.actor).await.unwrap();
    assert_eq!(view.account.balance, 30);
    assert_eq!(
        view.events
            .iter()
            .filter(|item| item.kind == "refunded")
            .count(),
        1
    );
    assert_eq!(
        view.events
            .iter()
            .filter(|item| item.kind == "settled")
            .count(),
        2
    );
    let usage = ledger::member_usage(pool, &f.team, &f.actor)
        .await
        .unwrap();
    assert_eq!(usage[0].reserved, 50);
    assert_eq!(usage[0].settled, 20);
    assert_eq!(usage[0].refunded, 10);
}

#[tokio::test]
async fn go_v59_text_and_transcription_require_bound_receipts() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    // 两笔各 7 分的预留。指纹按 Go model.TeamGenerationChargeFingerprint 的固定字段顺序生成。
    let actor = ledger::Principal::local("workspace");
    sqlx::query("INSERT INTO dxtv_teams(id,workspace_id,name) VALUES ('team','workspace','legacy')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO dxtv_team_point_accounts(team_id,balance) VALUES ('team',86)")
        .execute(pool)
        .await
        .unwrap();
    for kind in ["text", "transcription"] {
        sqlx::query(
            "INSERT INTO tasks(id,user_id,project_id,status,route_run,result_json)
            VALUES ('task-'||?,'team','canvas',?,1,?)",
        )
        .bind(kind)
        .bind(if kind == "text" {
            "succeeded"
        } else {
            "failed"
        })
        .bind(r#"{"mode":"text","text":"result"}"#)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO dxtv_team_generation_charges
             (id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,
              status,kind,model_key,resolution,duration_ms,points,points_per_second,api_cost_micros,
              api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
             VALUES('charge-'||?1,'team','member','op-'||?1,'hash','canvas','node','task-'||?1,1,
             'reserved',?1,'m','',0,7,0,0,0,1,1,1,'2026-12-26','2026-12-26')",
        ).bind(kind).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO dxtv_team_text_submissions(task_id,team_id,charge_id,route_run,
        charge_fingerprint,input_fingerprint,request_fingerprint,target_fingerprint,header_fingerprint,
        max_output_tokens,state,result_json) VALUES ('task-text','team','charge-text',1,
        '4c290081128a5317e89d450c925f1c101bb250a04cfce35edb46254a83e9ccad',
        'input','request','target','header',40,'received',?)")
        .bind(r#"{"text":"other","mode":"text"}"#).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO team_transcription_quotes
        (id,team_id,member_id,operation_id,canvas_id,node_id,resource_id,canvas_revision,
        resource_fingerprint,source_sha256,audio_sha256,audio_samples,language,model_id,
        connection_fingerprint,target_fingerprint,catalog_revision,rate_revision,points_per_minute,points,expires_at)
        VALUES('quote','team','other-member','speech-op','canvas','node','res',1,'fp','src','aud',16000,
        'zh','m','cfp','tfp',1,1,7,7,'2026-12-26 10:14:00.120+08:00')").execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO team_transcription_submissions
        (task_id,charge_id,quote_id,team_id,member_id,operation_id,canvas_id,node_id,route_run,
        request_hash,quote_fingerprint,charge_fingerprint,state)
        VALUES('task-transcription','charge-transcription','quote','team','member','speech-op',
        'canvas','node',1,'hash','c3c7fb9937e51ae373e26ed93859f32dfd851431e254066f8f4d651f3aa68c7e',
        '16f009c3aa73503f6798c20890ca8388e4e17775110fb9ed4305e1e56914f0fb','not_sent')",
    )
    .execute(pool)
    .await
    .unwrap();
    let before = ledger::account(pool, "team", &actor).await.unwrap();
    assert_eq!(before.account.balance, 86);
    assert!(before.events.is_empty());
    sqlx::query("UPDATE dxtv_team_text_submissions SET result_json=?")
        .bind(r#"{"text":"result","mode":"text"}"#)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE team_transcription_quotes SET member_id='member', points_per_minute=99")
        .execute(pool)
        .await
        .unwrap();
    let text = ledger::account(pool, "team", &actor).await.unwrap();
    assert_eq!(text.events.len(), 1);
    assert_eq!(text.events[0].kind, "settled");
    sqlx::query("UPDATE team_transcription_quotes SET points_per_minute=7")
        .execute(pool)
        .await
        .unwrap();
    let reviewed = ledger::account(pool, "team", &actor).await.unwrap();
    assert_eq!(reviewed.account.balance, 93);
    assert_eq!(reviewed.events.len(), 2);
    assert_eq!(
        reviewed
            .events
            .iter()
            .filter(|e| e.kind == "refunded")
            .count(),
        1
    );
}
