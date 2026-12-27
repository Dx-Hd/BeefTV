use super::*;

#[tokio::test]
#[ignore = "requires Bun and installed web dependencies"]
async fn web_polling_and_active_list_share_the_router_and_one_live_task() {
    let f = seeded(100).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = f.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let bun = std::env::var_os("BEEFTV_TEST_BUN").unwrap_or_else(|| "bun".into());
    let child = tokio::process::Command::new(bun)
        .current_dir("../../../web")
        .arg("test/fixtures/team-task-status.ts")
        .env("BEEFTV_STATUS_ORIGIN", &origin)
        .env("BEEFTV_STATUS_SESSION", &f.token)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .kill_on_drop(true)
        .status()
        .await;
    server.abort();
    f.close().await;
    assert!(
        child
            .expect("请将 BEEFTV_TEST_BUN 设为 Bun 可执行文件路径")
            .success()
    );
}
const PATH: &str = "/generation/batch/status";
const URL: &str = "/api/team/generation/batch/status";

async fn seeded(count: usize) -> Fixture {
    let f = Fixture::new().await;
    f.worker.shutdown();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let image = media::png();
    let stored = LocalResourceStore::from_data_dir(f.db.data_dir())
        .put_bytes(&f.team, "result", None, Some("image/png"), &image)
        .await
        .unwrap();
    repo::create_resource(
        f.db.pool(),
        &f.team,
        repo::CreateResourceInput {
            id: Some("result".into()),
            kind: "image".into(),
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: "image/png".into(),
            size: stored.size,
            width: 4,
            height: 3,
            duration_ms: 0,
            etag: stored.etag,
        },
    )
    .await
    .unwrap();
    let nodes=(0..count).map(|i| {
        let mut n=json!({"id":format!("node-t{i}"),"type":"image","metadata":{"taskId":format!("t{i}"),"storageKey":"resource:result"}});
        if i==99 || i==102 { n["metadata"].as_object_mut().unwrap().remove("storageKey"); }
        if i==104 || i==105 {
            n["type"]=json!("text");
            n["metadata"]=json!({"taskId":format!("t{i}"),"content":"文本结果"});
            if i==104{n["metadata"]["teamTextResultTaskId"]=json!("t104");}
        }
        n
    }).collect::<Vec<_>>();
    f.create_canvas("shots", json!({"nodes":nodes,"connections":[]}))
        .await;
    f.create_canvas("sibling", json!({"nodes":[],"connections":[]}))
        .await;
    let mut tx = f.db.pool().begin().await.unwrap();
    sqlx::query("WITH RECURSIVE src(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM src WHERE n+1<?1)
        INSERT INTO tasks (id,user_id,project_id,type,status,stage,progress,prompt,input_json,result_json,created_at,updated_at)
        SELECT 't'||n,?2,'shots','team_image',CASE WHEN n=99 THEN 'running' ELSE 'succeeded' END,'',45,
        'secret-prompt','{\"private\":true}','{\"resourceId\":\"result\"}','2026-01-01','2026-01-01' FROM src")
        .bind(count as i64).bind(&f.team).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO rs_team_jobs(task_id,team_id,member_id,operation_id,position,scene,request_hash,hosted,batch,bind,source_revision)
        SELECT id,user_id,?1,id,0,CASE WHEN id IN ('t104','t105') THEN 'text' WHEN id='t106' THEN 'upscale'
         WHEN id='t110' THEN 'assistant' WHEN id='t111' THEN 'workflow' ELSE 'media' END,'secret-hash',1,0,1,1
        FROM tasks WHERE user_id=?2").bind(&f.member).bind(&f.team).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO dxtv_team_generation_charges(
        id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,status,kind,model_key,resolution,
        duration_ms,points,points_per_second,api_cost_micros,api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
        SELECT 'charge-'||task_id,team_id,member_id,operation_id,request_hash,'shots','node-'||task_id,task_id,0,
        CASE WHEN task_id IN ('t99','t101','t103') THEN 'reserved' WHEN task_id IN ('t112','t113') THEN 'refunded' ELSE 'settled' END,
        CASE WHEN scene IN ('text','upscale') THEN scene ELSE 'image' END,'studio::fixture','',0,3,0,0,0,1,1,1,'2026-01-01','2026-01-01'
        FROM rs_team_jobs WHERE team_id=?").bind(&f.team).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO task_bindings(id,user_id,task_id,canvas_project_id,node_id,status,delivered_resource_id,created_at,updated_at)
        SELECT id,team_id,task_id,canvas_id,node_id,'delivered','result','2026-01-01','2026-01-01'
        FROM dxtv_team_generation_charges WHERE team_id=? AND kind<>'text' AND task_id<>'t107'")
        .bind(&f.team).execute(&mut *tx).await.unwrap();
    for sql in [
        "UPDATE tasks SET result_json='{\"resultState\":\"MATERIALIZING\"}' WHERE id='t100'",
        "UPDATE tasks SET status='failed',error_code='DELIVERY_PENDING',result_json='{\"expectedOutputs\":1}' WHERE id='t101'",
        "UPDATE tasks SET type='team_text',result_json='{\"text\":\"文本结果\"}' WHERE id IN ('t104','t105')",
        "UPDATE tasks SET type='team_upscale' WHERE id='t106'",
        "UPDATE tasks SET result_json='{' WHERE id='t108'",
        "UPDATE tasks SET progress='broken' WHERE id='t109'",
        "UPDATE tasks SET status='cancelled',result_json='' WHERE id='t112'",
        "UPDATE tasks SET status='failed',result_json='',error_code='REQUEST_NOT_SENT',error='未发送' WHERE id='t113'",
        "UPDATE tasks SET project_id='sibling' WHERE id='t114'",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    f
}

fn list(count: usize) -> Value {
    json!({"canvasId":"shots","taskIds":(0..count).map(|i|format!("t{i}")).collect::<Vec<_>>()})
}

#[tokio::test]
async fn batch_observes_delivery_and_permissions_without_exposing_other_tasks() {
    let f = seeded(245).await;
    let observed = f.post(PATH, list(100)).await;
    let live = observed["items"].as_array().unwrap();
    assert_eq!(live.len(), 100);
    assert_eq!(live.iter().filter(|t| t["active"] == true).count(), 1);
    assert!(
        live.iter()
            .filter(|t| t["charge"]["taskId"] != "t99")
            .all(|t| t["pollAfterMs"] == 0)
    );
    let mut request_body = list(245);
    request_body["taskIds"].as_array_mut().unwrap().extend([
        json!("t99"),
        json!("nonexistent"),
        json!(""),
    ]);
    let response = f.post(PATH, request_body).await;
    assert_eq!(response["canvasId"], "shots");
    assert_eq!(response["canvasRevision"], 1);
    assert!(!response.to_string().contains("secret-"));
    assert!(!response.to_string().contains("文本结果"));
    let rows = response["items"].as_array().unwrap();
    let item = |id: &str| rows.iter().find(|v| v["charge"]["taskId"] == id).unwrap();
    assert_eq!(rows.len(), 242);
    for id in ["t109", "t110", "t114"] {
        assert!(rows.iter().all(|v| v["charge"]["taskId"] != id));
    }
    assert_eq!(item("t99")["outcome"]["phase"], "running");
    assert_eq!(item("t100")["outcome"]["phase"], "fetching");
    assert_eq!(item("t101")["outcome"]["phase"], "retrievable");
    for id in ["t102", "t105", "t107"] {
        assert_eq!(item(id)["outcome"]["reason"], "delivery_pending");
        assert_eq!(item(id)["active"], true);
    }
    assert_eq!(item("t103")["outcome"]["reason"], "settlement_pending");
    assert_eq!(item("t103")["charge"]["status"], "reserved");
    assert_eq!(item("t104")["pollAfterMs"], 0);
    assert_eq!(item("t106")["charge"]["kind"], "upscale");
    assert_eq!(item("t108")["outcome"]["reason"], "evidence_unavailable");
    assert_eq!(item("t111")["active"], false);
    assert_eq!(item("t112")["taskStatus"], "cancelled");
    assert_eq!(item("t112")["pollAfterMs"], 0);
    assert_eq!(item("t113")["charge"]["status"], "refunded");
    assert_eq!(item("t113")["errorCode"], "REQUEST_NOT_SENT");
    assert_eq!(item("t113")["error"], "未发送");
    eprintln!(
        "Batch status 100 IDs => 99 delivered, one live. 245 IDs => {} visible including incomplete, cancelled, failed, and pending settlement",
        rows.len()
    );
    let bad = f.call(Method::POST, PATH, list(501)).await;
    assert_eq!(bad.0, StatusCode::BAD_REQUEST);
    let single = f.get("/generation/task/t99").await;
    assert_eq!(single["outcome"], item("t99")["outcome"]);
    assert_eq!(single["charge"], item("t99")["charge"]);
    let upscale = f.get("/generation/task/t106").await;
    assert_eq!(upscale["charge"], item("t106")["charge"]);
    assert_eq!(upscale, f.get("/upscale/task/t106").await);
    let none = f
        .post(PATH, json!({"canvasId":"sibling","taskIds":["t99"]}))
        .await;
    assert_eq!(none["items"], json!([]));
    let outsider = create_team(&f.app, &f.owner, "其他团队").await;
    for (token, code) in [("", 401), (outsider.as_str(), 404)] {
        assert_eq!(
            request(&f.app, Method::POST, URL, token, Some(list(1)))
                .await
                .0
                .as_u16(),
            code
        );
    }
    for role in ["viewer", "editor", "admin"] {
        let invite = f.post("/invitations", json!({"role":role,"hours":1})).await;
        let account = support::register(&f.app, &format!("edge{role}")).await;
        let (_, joined) = request(
            &f.app,
            Method::POST,
            "/api/team/account/join",
            &account,
            Some(json!({"invitation":invite["code"]})),
        )
        .await;
        let member = joined["data"]["session"].as_str().unwrap();
        let (status, reply) = request(
            &f.app,
            Method::POST,
            URL,
            member,
            Some(json!({"canvasId":"shots","taskIds":["t99","t104","t110"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let visible = &reply["data"]["items"];
        if role == "admin" {
            assert_eq!(visible.as_array().unwrap().len(), 1);
            assert_eq!(visible[0]["charge"]["taskId"], "t99");
        } else {
            assert_eq!(visible, &json!([]));
        }
    }
    f.close().await;
}
