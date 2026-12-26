use super::*;
use beeftv_db::{DbConfig, repo, repo_skill_context::publication, repo_turns};
use std::{collections::BTreeMap, fs, path::PathBuf};
use uuid::Uuid;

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
async fn permission_is_bound_to_owner_and_inflight_receipt_survives_reopen() {
    let root = Temp(std::env::temp_dir().join(format!("beeftv-skill-service-{}", Uuid::new_v4())));
    fs::create_dir(&root.0).unwrap();
    let config = DbConfig::from_data_dir(&root.0);
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let user = "owner";
    let canvas = repo::create_canvas_project(
        db.pool(),
        user,
        None,
        "技能".into(),
        "{}".into(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap()
    .id;
    let session = repo::create_agent_session(
        db.pool(),
        user,
        "脚本验证".into(),
        canvas.clone(),
        String::new(),
        String::new(),
        50,
    )
    .await
    .unwrap();
    let pkg = publication::create(
        &db,
        user,
        Some(&canvas),
        "计数",
        "本地脚本",
        BTreeMap::from([
            ("SKILL.md".into(), b"Count entries".to_vec()),
            (
                "script/report.js".into(),
                b"console.log(stdin.length);".to_vec(),
            ),
            (
                "script/other.js".into(),
                b"process.stderr.write('bad'); process.exit(2);".to_vec(),
            ),
        ]),
    )
    .await
    .unwrap();
    let pin = Pin::parse(&pkg).unwrap().identity();
    let mut call = pin.clone();
    call["canvasId"] = json!(canvas);
    call["scriptPath"] = json!("script/report.js");
    call["stdin"] = json!("S".repeat(190));
    let admission = |id| repo_turns::Admission {
        host_turn: None,
        user,
        canvas: &canvas,
        session: &session.id,
        request: id,
        permission: "canvas",
        hash: "sample",
        body: &Value::Null,
        continuation: "",
    };
    repo::put_system_setting(
        db.pool(),
        "assistant_settings",
        r#"{"skillScriptAutoRun":true}"#,
        "other",
    )
    .await
    .unwrap();
    let t = repo_turns::begin(db.pool(), admission("test-1"))
        .await
        .unwrap()
        .0;
    bind(
        &db,
        user,
        &canvas,
        &session.id,
        &t.id,
        std::slice::from_ref(&pin),
    )
    .await
    .unwrap();
    let first = propose(&db, user, &t.id, &call).await.unwrap();
    assert_eq!(first["status"], "requires_confirmation");
    assert!(!first.to_string().contains(&"S".repeat(190)));
    let id = first["proposal"]["proposalId"].as_str().unwrap();
    repo_turns::finish(db.pool(), &t, "completed", &json!({"reply":"confirm"}))
        .await
        .unwrap();
    db.pool().close().await;
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    assert!(
        decide(&db, "other", &canvas, &t.id, id, false, false)
            .await
            .is_err()
    );
    let (receipt, fresh) = decide(&db, user, &canvas, &t.id, id, true, false)
        .await
        .unwrap();
    assert!(fresh);
    assert_eq!(receipt["result"]["stdout"], "190\n");
    let (repeated, fresh) = decide(&db, user, &canvas, &t.id, id, false, false)
        .await
        .unwrap();
    assert!(!fresh);
    assert_eq!(repeated, receipt);
    let t = repo_turns::begin(db.pool(), admission("test-2"))
        .await
        .unwrap()
        .0;
    bind(&db, user, &canvas, &session.id, &t.id, &[])
        .await
        .unwrap();
    let approved = propose(&db, user, &t.id, &call).await.unwrap();
    assert_eq!(approved["status"], "completed");
    let mut changed = call.clone();
    changed["args"] = json!(["not-approved"]);
    assert_eq!(
        propose(&db, user, &t.id, &changed).await.unwrap()["status"],
        "requires_confirmation"
    );
    changed = call.clone();
    changed["stdin"] = json!("different");
    assert_eq!(
        propose(&db, user, &t.id, &changed).await.unwrap()["status"],
        "requires_confirmation"
    );
    call["scriptPath"] = json!("script/other.js");
    assert_eq!(
        propose(&db, user, &t.id, &call).await.unwrap()["status"],
        "requires_confirmation"
    );
    repo_turns::finish(db.pool(), &t, "completed", &json!({"reply":"confirm"}))
        .await
        .unwrap();
    repo::put_system_setting(
        db.pool(),
        "assistant_settings",
        r#"{"skillScriptAutoRun":true}"#,
        user,
    )
    .await
    .unwrap();
    let t = repo_turns::begin(db.pool(), admission("test-3"))
        .await
        .unwrap()
        .0;
    bind(&db, user, &canvas, &session.id, &t.id, &[])
        .await
        .unwrap();
    let failed = propose(&db, user, &t.id, &call).await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["result"]["exitCode"], 2);
    assert_eq!(failed["result"]["stderr"], "bad");
    db.pool().close().await;
}
