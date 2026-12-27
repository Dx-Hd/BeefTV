use beeftv_db::{Database, repo_team_projects as p};
use serde_json::json;

#[tokio::test]
async fn nullable_go_canvas_headers_backfill_without_crossing_owners() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO workspaces(id,name,created_at,updated_at) VALUES('a','fixture',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
        INSERT INTO canvas_projects(id,user_id,payload_json)
        VALUES('legacy','a','{}'),('ownerless',NULL,'{}'),('unknown','b',NULL)",
    )
    .execute(pool)
    .await
    .unwrap();
    db.ensure_core_tables().await.unwrap();
    let page = |owner: &'static str| async move {
        let query = serde_json::from_value(json!({"page":1})).unwrap();
        beeftv_db::repo_canvas::page(pool, owner, &query)
            .await
            .unwrap()
    };
    let own = page("a").await;
    assert_eq!(own["total"], 1);
    assert_eq!(own["projects"][0]["createdAt"], "");
    assert_eq!(own["projects"][0]["updatedAt"], "");
    assert_eq!(page("b").await["projects"][0]["id"], "unknown");
    sqlx::query("UPDATE canvas_projects SET user_id=NULL WHERE id='legacy'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(page("a").await["total"], 0);
    sqlx::query("UPDATE canvas_projects SET user_id='b' WHERE id='ownerless'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(page("b").await["total"], 2);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM canvas_projects")
            .fetch_one(pool)
            .await
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn go_v59_existing_units_assets_and_version_links_are_scoped_to_attached_canvas() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(pool)
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO projects(id,user_id,name,status,revision) VALUES('p','a','甲','active',2),('q','b','乙','active',1);
        INSERT INTO canvas_projects(id,user_id,project_id,title,payload_json) VALUES
         ('a1','a','p','一','{}'),('b1','b','q','二','{}'),('loose','a','','游离','{}');
        INSERT INTO project_units(id,project_id,kind,title,source_text,status,word_count,position,created_at,updated_at)
            VALUES('u','p','episode','第一集','剧本原文','ready',4,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
                  ('u2','q','episode','私有','隔离','ready',2,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
        INSERT INTO assets(id,user_id,title,kind,category,status,payload_json,updated_at)
            VALUES('foreign','b','其他团队','image','other','confirmed','{}',CURRENT_TIMESTAMP);
        INSERT INTO project_asset_links(id,project_id,asset_id) VALUES('stray','p','foreign');
        INSERT INTO project_asset_folders(id,project_id,name) VALUES ('folder','p','角色');
        INSERT INTO resources(id,user_id,kind,mime_type,status) VALUES ('view','a','image','image/png','ready'),
         ('sample','a','audio','audio/wav','ready'),('private','b','image','image/png','ready');"
    ).execute(pool).await.unwrap();
    let info = p::detail(pool, "a", "a1", "p").await.unwrap();
    assert_eq!(info["units"][0]["sourceText"], "");
    assert_eq!(info["assetFolders"][0]["name"], "角色");
    assert_eq!(info["assets"], json!([]));
    assert_eq!(
        p::unit(pool, "a", "a1", "p", "u").await.unwrap()["unit"]["sourceText"],
        "剧本原文"
    );
    assert!(p::unit(pool, "a", "a1", "p", "u2").await.is_err());
    assert!(p::detail(pool, "a", "loose", "p").await.is_err());
    assert!(p::detail(pool, "b", "a1", "p").await.is_err());
    let created = p::edit_character(
        pool,
        "a",
        "p",
        "",
        p::Change::Create,
        json!({
            "canvasId":"a1","name":"江月","definition":{"appearance":"卷发","aliases":["月月"]}
        }),
    )
    .await
    .unwrap();
    let asset = created["asset"]["id"].as_str().unwrap();
    let v = created["character"]["versionId"].as_str().unwrap();
    let images = |key: &str| json!({"canvasId":"a1","versionId":v,"representations":[{"role":"turnaround_sheet","resourceId":key}]});
    assert!(
        p::edit_character(pool, "a", "p", asset, p::Change::Images, images("private"))
            .await
            .is_err()
    );
    let with_images = p::edit_character(pool, "a", "p", asset, p::Change::Images, images("view"))
        .await
        .unwrap();
    assert_eq!(with_images["character"]["visualStatus"], "ready");
    let voice=p::edit_character(pool,"a","p",asset,p::Change::Bind,json!({
        "canvasId":"a1","versionId":with_images["character"]["versionId"],"sampleResourceId":"sample","voiceName":"样音"
    })).await.unwrap();
    assert_eq!(
        voice["character"]["voice"]["profile"]["sampleResourceId"],
        "sample"
    );
    assert_eq!(
        voice["character"]["representations"][0]["resourceId"],
        "view"
    );
    assert_eq!(
        p::character(pool, "a", "a1", "p", asset, Some(v))
            .await
            .unwrap()["character"]["visualStatus"],
        "missing"
    );
    assert!(
        p::character(pool, "b", "b1", "q", asset, None)
            .await
            .is_err()
    );
    sqlx::query("UPDATE projects SET status='archived' WHERE id='p'")
        .execute(pool)
        .await
        .unwrap();
    for (resource, source) in [("sample", "character_voice"), ("view", "character_version")] {
        let refs = beeftv_db::repo::find_resource_references(pool, "a", resource)
            .await
            .unwrap();
        assert!(refs.iter().any(|r| r.entity_type == source));
    }
    let linked = beeftv_db::repo::find_asset_references(pool, "a", asset)
        .await
        .unwrap();
    assert!(
        linked
            .iter()
            .any(|r| r.entity_type == "project" && r.entity_id == "p")
    );
    assert!(matches!(
        p::update_style(pool, "a", "a1", "p", 2, "s", "{}").await,
        Err(p::ProjectError::Conflict(_))
    ));
}
