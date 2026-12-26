use super::*;
use crate::{Database, repo, repo_project_assets};

async fn read(db: &Database, project: &str) -> Value {
    let mut tx = db.pool().begin().await.unwrap();
    read_in(&mut tx, "owner", project, None).await.unwrap()
}

#[tokio::test]
async fn change_stales_previous_production_without_rewriting_its_task_or_revision() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let project = repo::create_project(
        pool,
        "owner",
        repo::CreateProjectInput {
            name: "镜头任务".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let unit = repo::create_project_unit(
        pool,
        "owner",
        &project,
        repo::CreateProjectUnitInput {
            title: "第一章".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let initial = save(
        pool,
        "owner",
        &project,
        serde_json::from_value(json!({"unitId":unit,"title":"镜头","description":"雨中"})).unwrap(),
    )
    .await
    .unwrap();
    let shot = initial["shot"]["id"].as_str().unwrap();
    let rev = initial["shot"]["currentRevisionId"].as_str().unwrap();
    let insert = |kind: &'static str, key: &'static str, revision: &str| {
        sqlx::query("INSERT INTO shot_artifacts(id,project_id,unit_id,shot_id,revision_id,task_id,type,version,status,selected,metadata_json,created_at,updated_at)
            VALUES(?,?,?,?,?,?,'video',?,?,1,'{}','t','t')")
            .bind(key).bind(project.clone()).bind(unit.clone()).bind(shot).bind(revision.to_owned()).bind(format!("task-{key}"))
            .bind(key.parse::<i64>().unwrap()).bind(kind).execute(pool)
    };
    insert("ready", "1", rev).await.unwrap();
    insert("failed", "2", rev).await.unwrap();
    let updated = revise(
        pool,
        "owner",
        &project,
        shot,
        serde_json::from_value(json!({"plotDescription":"雨停"})).unwrap(),
    )
    .await
    .unwrap();
    let current = read(&db, &project).await;
    let artifacts = &current["shotArtifacts"];
    assert_eq!(artifacts[0]["status"], "stale");
    assert_eq!(artifacts[0]["selected"], false);
    assert_eq!(artifacts[0]["taskId"], "task-1");
    assert_eq!(artifacts[0]["revisionId"], rev);
    assert_eq!(artifacts[1]["status"], "failed");
    let next = updated["revision"]["id"].as_str().unwrap();
    insert("ready", "3", next).await.unwrap();

    let asset = repo::create_asset(
        pool,
        "owner",
        "image".into(),
        "prop".into(),
        "雨伞".into(),
        "{}".into(),
        String::new(),
    )
    .await
    .unwrap();
    let linked = repo_project_assets::link(pool, "owner", &project, json!({"assetId":asset.id}))
        .await
        .unwrap();
    let r = link(
        pool,
        "owner",
        &project,
        shot,
        serde_json::from_value(json!({
            "assetVersionId":linked["asset"]["primaryVersionId"],"role":"reference"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        read(&db, &project).await["shotArtifacts"][2]["status"],
        "stale"
    );
    insert("ready", "4", next).await.unwrap();
    unlink(
        pool,
        "owner",
        &project,
        shot,
        r["reference"]["id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let before = read(&db, &project).await;
    assert_eq!(before["shotArtifacts"][3]["status"], "stale");
    sqlx::query("INSERT INTO production_task_links(id,task_id,project_id,unit_id,shot_id,created_at,updated_at)
        VALUES('link','task-1',?,?,?,'t','t')").bind(&project).bind(&unit).bind(shot).execute(pool).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_after_delete BEFORE INSERT ON shot_revisions
        BEGIN SELECT RAISE(ABORT, 'fixture expected failure'); END",
    )
    .execute(pool)
    .await
    .unwrap();
    let revision = repo::get_project(pool, "owner", &project)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let input=serde_json::from_value(json!({"expectedRevision":revision,"expectedShotIds":[shot],"shots":[{"title":"新镜","description":"下一场景"}]})).unwrap();
    assert!(matches!(
        replace(pool, "owner", &project, &unit, input).await,
        Err(ReplaceError::Db(DbError::Sqlx(_)))
    ));
    assert_eq!(read(&db, &project).await, before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM production_task_links WHERE id='link'")
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        repo::get_project(pool, "owner", &project)
            .await
            .unwrap()
            .unwrap()
            .revision,
        revision
    );
    delete(pool, "owner", &project, shot).await.unwrap();
    assert_eq!(read(&db, &project).await["shotArtifacts"], json!([]));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM production_task_links WHERE id='link'")
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn chapter_version_references_are_unique_and_the_limit_is_atomic() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let project = repo::create_project(
        pool,
        "owner",
        repo::CreateProjectInput {
            name: "镜头引用".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let unit = repo::create_project_unit(
        pool,
        "owner",
        &project,
        repo::CreateProjectUnitInput {
            title: "第 1 章".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let asset = repo::create_asset(
        pool,
        "owner",
        "image".into(),
        "prop".into(),
        "道具".into(),
        "{}".into(),
        String::new(),
    )
    .await
    .unwrap();
    let linked = repo_project_assets::link(pool, "owner", &project, json!({"assetId":asset.id}))
        .await
        .unwrap();
    let mut ids = vec![linked["asset"]["primaryVersionId"].clone()];
    for i in 0..6 {
        let row = repo_project_assets::version(
            pool,
            "owner",
            &project,
            &asset.id,
            json!({"note":format!("版本{i}")}),
        )
        .await
        .unwrap();
        ids.push(row["version"]["id"].clone());
    }
    let revision = repo::get_project(pool, "owner", &project)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let mut refs = ids[..6].to_vec();
    refs.extend([ids[0].clone(), json!("")]);
    let input = |version, refs: Vec<Value>| {
        serde_json::from_value(json!({
        "expectedRevision":version,"shots":[{"title":"道具","description":"陈设","assetVersionIds":refs}]
    })).unwrap()
    };
    let result = replace(pool, "owner", &project, &unit, input(revision, refs))
        .await
        .unwrap();
    let shot = result["shots"][0]["id"].as_str().unwrap();
    let before = read(&db, &project).await;
    assert_eq!(before["shotReferences"].as_array().unwrap().len(), 6);
    assert!(matches!(
        replace(pool, "owner", &project, &unit, input(revision + 1, ids)).await,
        Err(ReplaceError::Db(DbError::Invalid(_)))
    ));
    assert_eq!(read(&db, &project).await, before);
    assert_eq!(
        repo::get_project(pool, "owner", &project)
            .await
            .unwrap()
            .unwrap()
            .revision,
        revision + 1
    );
    sqlx::query("UPDATE projects SET status='archived' WHERE id=?")
        .bind(&project)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        delete(pool, "owner", &project, shot).await,
        Err(DbError::Conflict(_))
    ));
    assert_eq!(read(&db, &project).await, before);
}
