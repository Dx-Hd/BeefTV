use super::*;

#[tokio::test]
async fn editor_only_offers_priced_models_in_the_team_scope() {
    let f = Fixture::new().await;
    f.db.ensure_core_tables().await.unwrap();
    let ops = "/canvas-workflow-operations";
    let image = |v: &Value| {
        v["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == "generate.image")
            .unwrap()
            .clone()
    };
    assert!(image(&f.get(ops).await)["unavailableReason"].is_string());
    configure_images(&f, "http://127.0.0.1:1/v1").await;
    model_config::save(f.db.data_dir(),json!({"channels":[{"id":"private","models":["test"],"baseUrl":"http://127.0.0.1:1/v1","interfaceType":"openai-image","apiKey":"do-not-expose"}]}),1).unwrap();
    let models = f.get(ops).await;
    let op = image(&models);
    assert_eq!(op["fields"][0]["options"].as_array().unwrap().len(), 1);
    assert_eq!(op["fields"][0]["options"][0]["value"], "studio::still");
    assert!(
        !models.to_string().contains("only-in-test") && !models.to_string().contains("private::")
    );
    let template = |model: &str| {
        json!({"name":"团队图片","definition":{"version":1,"nodes":[
        {"role":"operation","id":"generate","mediaType":"image","operationId":"generate.image","config":{"modelOption":model,"prompt":"画面"}}],
        "outputNodeIds":["generate"]}})
    };
    let p = "/canvas-workflows";
    assert_eq!(
        f.call(Method::POST, p, template("private::test")).await.0,
        StatusCode::BAD_REQUEST
    );
    let saved = f.post(p, template("studio::still")).await;
    let editor = f
        .get(&format!("{p}/{}/editor", saved["id"].as_str().unwrap()))
        .await;
    assert_eq!(image(&editor), op);
    assert_eq!(f.balance().await, 100);
    f.close().await;
}

#[tokio::test]
async fn go_v59_preserves_template_revisions_and_team_history_without_dispatch() {
    let root = std::env::temp_dir().join(format!("workflow-import-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&root))
        .await
        .unwrap();
    let pool = db.pool();
    sqlx::raw_sql(include_str!(
        "../../../beeftv-db/tests/fixtures/go_v59_schema.sql"
    ))
    .execute(pool)
    .await
    .unwrap();
    db.ensure_core_tables().await.unwrap();
    let (app, worker, _) = router(&db).await;
    let account = register(&app, "legacyworkflow").await;
    let token = create_team(&app, &account, "旧版工作流").await;
    let (_, me) = request(&app, Method::GET, "/api/team/me", &token, None).await;
    let team = me["data"]["teamId"].as_str().unwrap();
    let member = me["data"]["id"].as_str().unwrap();
    let graph=json!({"version":1,"nodes":[{"role":"input","mediaType":"text","id":"line"}],"edges":[],"outputNodeIds":["two"]}).to_string();
    let native = repo::create_workflow_with_definition(
        pool,
        team,
        "同名".into(),
        "native".into(),
        graph.clone(),
    )
    .await
    .unwrap();
    for (owner, id) in [
        (team, "old-template"),
        (team, native.id.as_str()),
        ("another-team", "foreign"),
    ] {
        sqlx::query("INSERT INTO dxtv_team_canvas_workflows(id,team_id,creator_member_id,revision,name,description,definition_json,created_at,updated_at)
             VALUES (?,?,?,3,'同名','go',?,'2024-01-02','2024-01-03')").bind(id).bind(owner).bind(member).bind(&graph).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO dxtv_team_canvas_workflow_revisions(template_id,revision,team_id,name,definition_json) VALUES (?,2,?,'旧修订',?)")
          .bind(id).bind(owner).bind(&graph).execute(pool).await.unwrap();
    }
    for (owner, id, status) in [
        (team, "old-run", "waiting_confirmation"),
        (team, "old-complete", "succeeded"),
        ("another-team", "elsewhere", "succeeded"),
    ] {
        sqlx::query("INSERT INTO dxtv_team_canvas_workflow_runs
          (id,team_id,member_id,client_operation_id,request_hash,canvas_id,instance_id,template_id,template_revision,template_name,
          source_canvas_revision,canvas_revision,node_id,node_title,canvas_node_id,step_operation_id,status,confirmed_points,config_revision,rate_revision,resource_id,created_at)
          VALUES (?1,?2,?3,?1,'old','canvas','instance','old-template',3,'同名',2,3,'two','第二步','slot-2',?1,?4,4,3,2,'finished','2024-01-01')")
          .bind(id).bind(owner).bind(member).bind(status).execute(pool).await.unwrap();
    }
    for (seq, node, status, op) in [
        (0, "one", "succeeded", "op-1"),
        (1, "two", "waiting_confirmation", "old-run"),
    ] {
        sqlx::query("INSERT INTO dxtv_team_canvas_workflow_run_steps
          (id,team_id,run_id,sequence,node_id,node_title,node_json,canvas_node_id,step_operation_id,status,
           canvas_revision,delivery_canvas_revision,confirmed_points,config_revision,rate_revision,task_id,resource_id)
           VALUES (?1,?2,'old-run',?3,?1,?1,'{}',?1,?4,?5,2,2,3,2,1,'old-task','old-photo')")
        .bind(node).bind(team).bind(seq).bind(op).bind(status).execute(pool).await.unwrap();
    }
    for _ in 0..2 {
        db.ensure_core_tables().await.unwrap();
    }
    let get = async |path: &str, expected: StatusCode| {
        let (status, v) =
            request(&app, Method::GET, &format!("/api/team{path}"), &token, None).await;
        assert_eq!(status, expected, "{path} {v}");
        v["data"].clone()
    };
    let ok = StatusCode::OK;
    let templates = get("/canvas-workflows", ok).await;
    assert_eq!(templates["workflows"].as_array().unwrap().len(), 2);
    assert_eq!(
        get(&format!("/canvas-workflows/{}", native.id), ok).await["description"],
        "native"
    );
    get(
        &format!("/canvas-workflows/{}/editor?revision=2", native.id),
        StatusCode::NOT_FOUND,
    )
    .await;
    get("/canvas-workflows/foreign", StatusCode::NOT_FOUND).await;
    assert_eq!(
        get("/canvas-workflows/old-template/editor?revision=2", ok).await["workflow"]["name"],
        "旧修订"
    );
    let history = get("/canvas-workflows/old-template/runs", ok).await;
    assert_eq!(history["runs"].as_array().unwrap().len(), 2);
    let old = get("/canvas-workflow-runs/old-run", ok).await;
    assert_eq!(old["steps"][0]["resourceId"], "old-photo");
    assert_eq!(old["steps"][1]["status"], "pending");
    assert_eq!(old["stepIndex"], 1);
    assert_eq!(old["status"], "waiting_confirmation");
    assert_eq!(
        get(
            "/canvas-workflow-runs?canvasId=canvas&instanceId=instance",
            ok
        )
        .await["run"],
        old
    );
    get("/canvas-workflow-runs/elsewhere", StatusCode::NOT_FOUND).await;
    let done = get("/canvas-workflow-runs/old-complete", ok).await;
    assert_eq!(done["outputs"][0]["resourceId"], "finished");
    let (status, _) = request(
        &app,
        Method::POST,
        "/api/team/canvas-workflow-runs/old-run/confirm",
        &token,
        Some(json!({})),
    )
    .await;
    assert!(!status.is_success());
    let (status,v)=request(&app,Method::POST,"/api/team/canvas-workflows/old-template/runs",&token,
        Some(json!({"clientOperationId":"old-run","canvasId":"canvas","instanceId":"instance","canvasRevision":2,"templateRevision":3}))).await;
    assert_eq!(status, ok, "{v}");
    assert_eq!(v["data"], old);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tasks")
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
    assert!(
        repo::delete_workflow(pool, team, "old-template")
            .await
            .unwrap()
    );
    db.ensure_core_tables().await.unwrap();
    get("/canvas-workflows/old-template", StatusCode::NOT_FOUND).await;
    assert_eq!(get("/canvas-workflow-runs/old-run", ok).await, old);
    worker.shutdown();
    db.pool().close().await;
    std::fs::remove_dir_all(root).unwrap();
}
