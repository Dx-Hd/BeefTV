use super::*;
use crate::{DbConfig, repo};
use std::{collections::BTreeMap, fs, path::PathBuf};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        for _ in 0..10 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
}

#[tokio::test]
async fn go_v59_manifest_is_verified_and_uninstall_revokes_read_without_losing_receipts() {
    let dir = Temp(std::env::temp_dir().join(format!("beeftv-skill-db-{}", uid())));
    fs::create_dir(&dir.0).unwrap();
    let db = Database::open(&DbConfig::from_data_dir(&dir.0))
        .await
        .unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("../../tests/fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let user = "editor";
    let canvas = repo::create_canvas_project(
        pool,
        user,
        None,
        "本地创作".into(),
        "{}".into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap()
    .id;
    let session = repo::create_agent_session(
        pool,
        user,
        "助手".into(),
        canvas.clone(),
        String::new(),
        String::new(),
        50,
    )
    .await
    .unwrap();
    let files = BTreeMap::from([
        ("SKILL.md".into(), b"verified v1".to_vec()),
        ("references/data.txt".into(), b"sample".to_vec()),
    ]);
    let draft = publication::create(&db, user, Some(&canvas), "技能", "测试", files)
        .await
        .unwrap();
    let pin = Pin::parse(&draft).unwrap();
    assert_eq!(
        pin.content_hash,
        digest(b"SKILL.md\0verified v1\0references/data.txt\0sample\0")
    );
    let selection = context::Change {
        session_id: session.id,
        expected_revision: 0,
        action: "activate".into(),
        request_id: "idempotent-request".into(),
        pins: vec![pin.identity()],
    };
    let active = context::change(&db, user, &canvas, &selection)
        .await
        .unwrap();
    assert_eq!(active.active_pins[0].skill_name, "技能");
    let preview: publication::Preview = serde_json::from_value(
        json!({"canvasId":canvas,"skillId":pin.skill_id,"publicationTarget":"new",
        "metadata":{"license":"MIT","requirements":["beeftv.canvas"]}}),
    )
    .unwrap();
    let result = publication::prepare(&db, user, preview).await.unwrap();
    let plan = result["plan"]["planId"].as_str().unwrap();
    assert_eq!(result["plan"]["status"], "awaiting_upload_confirmation");
    assert_eq!(result["plan"]["contentHash"], pin.content_hash);
    assert_eq!(
        result["plan"]["archiveSha256"],
        digest(
            fs::read(package::archive_path(&dir.0, &pin.skill_id, &pin.version_id, false).unwrap())
                .unwrap()
        )
    );
    assert_eq!(
        publication::status(&db, user, &canvas, plan).await.unwrap(),
        result["plan"]
    );
    assert!(
        publication::status(&db, "other", &canvas, plan)
            .await
            .is_err()
    );
    let refresh = context::Change {
        request_id: "refresh".into(),
        session_id: selection.session_id.clone(),
        action: "refresh".into(),
        expected_revision: 1,
        pins: vec![],
    };
    sqlx::query("UPDATE skill_files SET sha256='bad' WHERE skill_version_id=? AND path='references/data.txt'").bind(&pin.version_id).execute(pool).await.unwrap();
    assert_eq!(
        context::change(&db, user, &canvas, &refresh)
            .await
            .err()
            .unwrap()
            .status,
        409
    );
    sqlx::query("UPDATE user_skill_states SET added=0 WHERE user_id=? AND skill_id=?")
        .bind(user)
        .bind(&pin.skill_id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        context::change(&db, user, &canvas, &refresh)
            .await
            .err()
            .unwrap()
            .status,
        403
    );
    assert_eq!(
        context::change(&db, user, &canvas, &selection)
            .await
            .unwrap()
            .scope_id,
        active.scope_id
    );
    assert_eq!(
        package::catalog(&db, user, "", "", 0, 50).await.unwrap()["total"],
        0
    );
    assert_eq!(db.schema_status().await.unwrap().current, 59);
    db.pool().close().await;
}

#[tokio::test]
async fn revoked_or_undone_turn_cannot_claim_a_pending_script() {
    use crate::repo_turns;
    let dir = Temp(std::env::temp_dir().join(format!("beeftv-skill-db-{}", uid())));
    fs::create_dir(&dir.0).unwrap();
    let db = Database::open(&DbConfig::from_data_dir(&dir.0))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let user = "owner";
    let canvas = repo::create_canvas_project(
        pool,
        user,
        None,
        "校验".into(),
        "{}".into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap()
    .id;
    let session = repo::create_agent_session(
        pool,
        user,
        "助手".into(),
        canvas.clone(),
        String::new(),
        String::new(),
        30,
    )
    .await
    .unwrap();
    let item = publication::create(
        &db,
        user,
        Some(&canvas),
        "受审脚本",
        "校验",
        BTreeMap::from([
            ("SKILL.md".into(), b"Check".to_vec()),
            ("scripts/verify.js".into(), b"console.log(1)".to_vec()),
        ]),
    )
    .await
    .unwrap();
    let pin = Pin::parse(&item).unwrap().identity();
    let t = repo_turns::begin(
        pool,
        repo_turns::Admission {
            host_turn: None,
            user,
            canvas: &canvas,
            session: &session.id,
            request: "check-script",
            permission: "canvas",
            hash: "test",
            body: &Value::Null,
            continuation: "",
        },
    )
    .await
    .unwrap()
    .0;
    context::bind(
        &db,
        user,
        &canvas,
        &session.id,
        &t.id,
        std::slice::from_ref(&pin),
        false,
    )
    .await
    .unwrap();
    let mut args = pin;
    args["canvasId"] = json!(canvas);
    args["scriptPath"] = json!("scripts/verify.js");
    let pending = scripts::propose(&db, user, &t.id, args, String::new())
        .await
        .unwrap();
    let id = pending.proposal["proposalId"].as_str().unwrap();
    repo_turns::finish(pool, &t, "completed", &json!({"reply":"confirm"}))
        .await
        .unwrap();
    for (revoked, undone) in [(true, false), (false, true)] {
        sqlx::query("UPDATE rs_assistant_turns SET intent_revoked=?,output_json=? WHERE id=?")
            .bind(revoked)
            .bind(json!({"undone":undone}).to_string())
            .bind(&t.id)
            .execute(pool)
            .await
            .unwrap();
        assert!(
            scripts::claim(&db, user, &t.id, id, &canvas, true, false)
                .await
                .is_err()
        );
        assert_eq!(
            turn_data(&db, user, &t.id).await.unwrap()["scriptProposals"][0]["status"],
            "pending"
        );
    }
    assert!(scripts::matches_receipt(
        &pending.proposal,
        "",
        &pending.request_hash
    ));
    assert!(!scripts::matches_receipt(
        &pending.proposal,
        "changed",
        &pending.request_hash
    ));
    db.pool().close().await;
}
