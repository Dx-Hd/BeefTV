use super::*;
use support::{create_team, register, request};

async fn seed(db: &Database, user: &str, prefix: &str) {
    sqlx::query("WITH RECURSIVE sample(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM sample WHERE n<500)
        INSERT INTO canvas_workflows(id,user_id,revision,name,description,definition_json,recipe_cipher,created_at,updated_at)
        SELECT printf('%s-%03d',?1,n),?2,1,printf('%s-%03d',?1,n),'','{\"version\":1,\"nodes\":[],\"edges\":[],\"outputNodeIds\":[]}',
           '','2026-01-01',CASE WHEN n=0 THEN '2026-01-01' ELSE '2026-02-02' END FROM sample")
        .bind(prefix).bind(user).execute(db.pool()).await.unwrap();
}

async fn read(app: &Router, path: &str, token: &str, expected: u16) -> Value {
    let (status, res) = request(app, Method::GET, path, token, None).await;
    assert_eq!(status.as_u16(), expected, "{} {}", path, res["msg"]);
    assert_eq!(res["code"] == 0, expected == 200);
    res["data"].clone()
}

async fn check_pages(app: &Router, token: &str, path: &str, prefix: &str) -> String {
    let first = read(app, path, token, 200).await;
    assert_eq!(first["workflows"].as_array().unwrap().len(), 500);
    let cursor = first["nextCursor"].as_str().unwrap();
    let last = read(app, &format!("{path}?cursor={cursor}"), token, 200).await;
    assert_eq!(last["workflows"].as_array().unwrap().len(), 1);
    assert!(last.get("nextCursor").is_none());
    let oldest = format!("{prefix}-000");
    assert_eq!(last["workflows"][0]["id"], oldest);
    let reopened = read(app, &format!("{path}/{oldest}/editor"), token, 200).await;
    assert_eq!(reopened["workflow"]["id"], oldest);
    let mut collected = vec![];
    let mut next = format!("{path}?limit=111");
    for _ in 0..6 {
        let data = read(app, &next, token, 200).await;
        let items = data["workflows"].as_array().unwrap();
        assert!(items.len() <= 111);
        collected.extend(items.iter().map(|v| v["id"].as_str().unwrap().to_owned()));
        let Some(after) = data["nextCursor"].as_str() else {
            break;
        };
        next = format!("{path}?limit=111&cursor={after}");
    }
    assert_eq!(
        collected,
        (0..=500)
            .rev()
            .map(|n| format!("{prefix}-{n:03}"))
            .collect::<Vec<_>>()
    );
    cursor.into()
}

#[tokio::test]
async fn tied_timestamps_and_personal_team_cursors_are_scoped_and_stable() {
    let (app, db, user) = setup_app().await;
    let owner = register(&app, "workflowpages").await;
    let member = create_team(&app, &owner, "工作流分页").await;
    let me = read(&app, "/api/team/me", &member, 200).await;
    let team = me["teamId"].as_str().unwrap();
    let path = "/api/canvas-workflows";
    let team_path = "/api/team/canvas-workflows";
    assert_eq!(read(&app, path, "", 200).await, json!({"workflows":[]}));
    seed(&db, &user, "self").await;
    seed(&db, team, "team").await;
    let a = check_pages(&app, "", path, "self").await;
    let b = check_pages(&app, &member, team_path, "team").await;
    let personal_next = format!("{path}?cursor={a}");
    let team_next = format!("{team_path}?cursor={b}");
    let foreign = router(&db, "different-account");
    read(&foreign, &personal_next, "", 400).await;
    read(&app, &format!("{team_path}?cursor={a}"), &member, 400).await;
    read(&app, &format!("{path}?cursor={b}"), "", 400).await;
    read(&app, &team_next, "", 401).await;
    let another = register(&app, "anotherworkflow").await;
    let another = create_team(&app, &another, "另一个团队").await;
    read(&app, &team_next, &another, 400).await;
    read(&app, &format!("{team_path}/team-000/editor"), &another, 404).await;
    for q in [
        "limit=0",
        "limit=501",
        "limit=a",
        "cursor=",
        "cursor=invalid",
        "limit=1&limit=2",
    ] {
        read(&app, &format!("{path}?{q}"), "", 400).await;
    }
    read(&app, &format!("{path}?cursor={a}0"), "", 400).await;
    db.ensure_core_tables().await.unwrap();
    sqlx::query("UPDATE canvas_workflows SET name=name WHERE id='self-000'")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        read(&app, &personal_next, "", 200).await["workflows"][0]["id"],
        "self-000"
    );
    sqlx::query("UPDATE canvas_workflows SET updated_at='2026-04-01' WHERE id='self-000'")
        .execute(db.pool())
        .await
        .unwrap();
    read(&app, &personal_next, "", 409).await;
    assert_eq!(
        read(&app, &team_next, &member, 200).await["workflows"][0]["id"],
        "team-000"
    );
    let updated = read(&app, path, "", 200).await;
    assert_eq!(updated["workflows"][0]["id"], "self-000");
    let second = updated["nextCursor"].as_str().unwrap();
    repo::delete_workflow(db.pool(), &user, "self-001")
        .await
        .unwrap();
    read(&app, &format!("{path}?cursor={second}"), "", 409).await;
    assert!(read(&app, path, "", 200).await.get("nextCursor").is_none());
    let small = read(&app, &format!("{path}?limit=2"), "", 200).await;
    repo::create_workflow_with_definition(
        db.pool(),
        &user,
        "新增".into(),
        String::new(),
        "{}".to_string(),
    )
    .await
    .unwrap();
    read(
        &app,
        &format!("{path}?cursor={}", small["nextCursor"].as_str().unwrap()),
        "",
        409,
    )
    .await;
}
