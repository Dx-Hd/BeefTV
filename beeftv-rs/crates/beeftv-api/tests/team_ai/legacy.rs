use super::*;
use beeftv_core::password::sha256_hex;

const SESSION: &str = "durable:53573c66-3d19-470d-b84f-3c7003c3149c";
const OLD: &str = "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111";
const OPEN: &str = "bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222";
const ROOT: &str = "/api/team/assistant";

async fn legacy_fixture(f: &Fixture) -> String {
    let pool = f.s.db.pool();
    let ddl = include_str!("../../../beeftv-db/tests/fixtures/go_v59_schema.sql");
    for statement in ddl.lines().filter(|sql| {
        sql.starts_with("CREATE TABLE `dxtv_team_assistant_")
            || sql.starts_with("CREATE TABLE `dxtv_team_text_submissions`")
    }) {
        sqlx::raw_sql(statement).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO dxtv_teams(id,workspace_id,name,created_at,updated_at) VALUES('team',?,'archive',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
        .bind(&f.s.workspace_id).execute(pool).await.unwrap();
    sqlx::raw_sql("INSERT INTO dxtv_team_members(id,team_id,user_id,login,role,created_at,updated_at)
        SELECT 'member','team',id,'reader','editor',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM dxtv_team_users WHERE login='owner';
        INSERT INTO canvas_projects(id,user_id,payload_json,created_at,updated_at)
        VALUES('canvas','team','{\"id\":\"canvas\",\"nodes\":[],\"connections\":[]}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
        INSERT INTO dxtv_team_point_accounts(team_id,balance,updated_at) VALUES ('team',93,CURRENT_TIMESTAMP);")
        .execute(pool).await.unwrap();
    let token = Uuid::new_v4().simple().to_string();
    sqlx::query(
        "INSERT INTO dxtv_team_sessions(secret_hash,member_id,expires_at,created_at)
        VALUES (?,'member',datetime('now','+1 hour'),CURRENT_TIMESTAMP)",
    )
    .bind(sha256_hex(&token))
    .execute(pool)
    .await
    .unwrap();
    for (turn, mode, state, stage) in [
        (OLD, "edit", "closed", "reserved"),
        (OPEN, "read", "open", "quoted"),
    ] {
        sqlx::query("INSERT INTO dxtv_team_assistant_turns VALUES(?,'team','member','canvas',?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
            .bind(turn).bind(mode).bind(state).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO dxtv_team_assistant_model_proposals VALUES(?, 'call','m','prompt','input','hash','target','header',1,1,1,7,40,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
            .bind(turn).bind(stage).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO dxtv_team_assistant_operations VALUES(?,'__assistant_session_binding__','assistant.session.bind',?,0,CURRENT_TIMESTAMP)")
            .bind(turn).bind(sha256_hex(SESSION)).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO dxtv_team_assistant_receipts SELECT turn_id,operation_id,operation,payload_hash,expected_revision,?,created_at
         FROM dxtv_team_assistant_operations").bind(json!({"sessionId":SESSION}).to_string()).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO dxtv_team_assistant_operations VALUES(?,'edit','canvas.node.update','verified',5,CURRENT_TIMESTAMP)")
        .bind(OLD).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO dxtv_team_assistant_receipts SELECT turn_id,operation_id,operation,payload_hash,expected_revision,?,created_at
        FROM dxtv_team_assistant_operations WHERE operation_id='edit'").bind(json!({"revision":6,"nodeId":"ok","apiKey":SECRET}).to_string())
        .execute(pool).await.unwrap();
    // Frozen Go fingerprint for the same text charge as the v59 settlement fixture.
    sqlx::raw_sql("INSERT INTO dxtv_team_generation_charges
        (id,team_id,member_id,operation_id,request_hash,canvas_id,node_id,task_id,route_run,status,kind,model_key,resolution,
         duration_ms,points,points_per_second,api_cost_micros,api_cost_micros_per_sec,rate_revision,config_revision,canvas_revision,created_at,updated_at)
         VALUES('charge-text','team','member','op-text','hash','canvas','node','task-text',1,'settled','text','m','',0,7,0,0,0,1,1,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
         INSERT INTO dxtv_team_text_submissions(task_id,team_id,charge_id,route_run,charge_fingerprint,input_fingerprint,request_fingerprint,target_fingerprint,header_fingerprint,max_output_tokens,state)
         VALUES('task-text','team','charge-text',1,'4c290081128a5317e89d450c925f1c101bb250a04cfce35edb46254a83e9ccad',
             'input','hash','target','header',40,'received')").execute(pool).await.unwrap();
    let raw = "data: {\"choices\":[{\"delta\":{\"content\":\"雨夜\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    sqlx::query("INSERT INTO dxtv_team_assistant_model_calls(turn_id,call_id,team_id,member_id,canvas_id,session_hash,task_id,charge_id,state,response_type,response_hash,response_body,created_at,updated_at)
        VALUES(?,'call','team','member','canvas','private','task-text','charge-text','received','text/event-stream',?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
        .bind(OLD).bind(sha256_hex(raw)).bind(raw).execute(pool).await.unwrap();
    token
}

#[tokio::test]
async fn go_v59_turns_and_settled_receipts_are_read_only_and_member_scoped() {
    let f = fixture().await;
    let token = legacy_fixture(&f).await;
    let (app, t) = (&f.app, token.as_str());
    let route = format!("{ROOT}/turns/{OLD}");
    let pending = format!("{ROOT}/turns/{OPEN}");
    let archived = get(app, t, &route).await;
    assert_eq!(archived["turn"]["state"], "closed");
    assert_eq!(archived["turn"]["readOnly"], true);
    assert_eq!(archived["tools"], json!([]));
    assert_eq!(get(app, t, &pending).await["tools"], json!([]));
    let evidence = get(app, t, &format!("{route}/model/calls")).await;
    assert_eq!(
        evidence["calls"],
        json!([{"callId":"call","modelKey":"m","state":"received","points":7,"chargeStatus":"settled"}])
    );
    let quote = get(app, t, &format!("{pending}/model/calls")).await;
    assert_eq!(quote["proposals"][0]["state"], "quoted");
    assert_eq!(quote["calls"], json!([]));
    let op = format!("{route}/receipt");
    let result = post_ok(app, t, &op, json!({"operationId":"edit"})).await;
    assert_eq!(result["expectedRevision"], 5);
    assert_eq!(result["result"], json!({"nodeId":"ok","revision":6}));
    assert_eq!(result["replayed"], true);
    let listed = get(app, t, &format!("{ROOT}/sessions?canvasId=canvas")).await;
    assert_eq!(listed["sessions"][0]["sessionId"], SESSION);
    assert_eq!(listed["sessions"][0]["turnCount"], 2);
    let history = format!("{ROOT}/history?canvasId=canvas&sessionId={SESSION}");
    let view = get(app, t, &history).await;
    assert_eq!(view["turns"][0]["reply"], "雨夜");
    assert_eq!(
        view["turns"][0]["operationReceipts"][0]["operationId"],
        "edit"
    );
    assert_eq!(view["turns"][1]["modelProposals"][0]["state"], "quoted");
    assert!(view["active"].is_null());
    post_ok(
        app,
        t,
        &format!("{ROOT}/sessions/activate"),
        json!({"sessionId":SESSION,"canvasId":"canvas"}),
    )
    .await;
    assert_eq!(
        get(app, t, &format!("{ROOT}/history?canvasId=canvas")).await,
        view
    );
    for path in [&history, &route, &pending] {
        deny(app, &f.token, Method::GET, path, Value::Null).await;
    }
    deny(app, t, Method::POST, &format!("{pending}/end"), json!({})).await;
    deny(
        app,
        t,
        Method::POST,
        &format!("{pending}/session"),
        json!({"sessionId":SESSION}),
    )
    .await;
    deny(app,t,Method::POST,&format!("{ROOT}/chat/confirm"),json!({"turnId":OPEN,"accepted":true,"callId":"call","sessionId":SESSION,"canvasId":"canvas"})).await;
    let pool = f.s.db.pool();
    let counts:(i64,i64,i64,String)=sqlx::query_as("SELECT (SELECT count(*) FROM team_ai_calls),(SELECT count(*) FROM dxtv_team_assistant_model_calls),
        (SELECT balance FROM dxtv_team_point_accounts WHERE team_id='team'),(SELECT state FROM dxtv_team_assistant_model_proposals WHERE turn_id=?)")
        .bind(OPEN).fetch_one(pool).await.unwrap();
    assert_eq!(counts, (0, 1, 93, "quoted".to_owned()));
    assert!(f.seen.lock().unwrap().is_empty());
    sqlx::query(
        "UPDATE dxtv_team_assistant_receipts SET payload_hash='altered' WHERE operation_id='edit'",
    )
    .execute(pool)
    .await
    .unwrap();
    deny(app, t, Method::POST, &op, json!({"operationId":"edit"})).await;
    sqlx::query("UPDATE dxtv_team_assistant_model_calls SET response_body='incomplete'")
        .execute(pool)
        .await
        .unwrap();
    deny(
        app,
        t,
        Method::GET,
        &format!("{route}/model/calls"),
        Value::Null,
    )
    .await;
    sqlx::query("UPDATE dxtv_team_members SET active=0 WHERE id='member'")
        .execute(pool)
        .await
        .unwrap();
    deny(app, t, Method::GET, &route, Value::Null).await;
}
