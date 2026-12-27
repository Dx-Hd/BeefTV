use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

async fn setup() -> Workspace {
    let w = Workspace::new().await;
    w.store("image", &png(), "image/png").await;
    w.store("elsewhere", &png(), "image/png").await;
    for (asset, rid) in [("still", "image"), ("not_here", "elsewhere")] {
        repo::upsert_asset(
            w.db.pool(),
            &w.user,
            asset,
            "image".into(),
            "other".into(),
            "active".into(),
            asset.into(),
            String::new(),
            String::new(),
            json!({"data":{"storageKey":format!("resource:{rid}")}}).to_string(),
        )
        .await
        .unwrap();
    }
    w.canvas("scene",json!([{"id":"frame","type":"image","metadata":{"storageKey":"resource:image","assetId":"still"}}])).await;
    w
}

fn timeline() -> Value {
    json!({"version":2,"durationMs":600,"tracks":[{"id":"track","kind":"video","label":"画面","locked":false,"order":2}],
    "clips":[{"id":"shot","kind":"image","trackId":"track","startMs":0,"durationMs":600,"nodeId":"frame"}]})
}

async fn update(w: &Workspace, op: &str, revision: i64, source: Value, status: u16) -> Value {
    w.run(
        &[],
        "canvas.timeline.update",
        op,
        json!({"canvasId":"scene","expectedRevision":revision,"timeline":source}),
        status,
    )
    .await
}

#[tokio::test]
async fn edits_retain_only_valid_output_and_reject_unbound_or_mismatched_direct_sources() {
    let w = setup().await;
    let mut first = timeline();
    let opts = json!({"width":1280,"height":720,"fps":24,"burnSubtitles":false,"sampleRate":48000});
    first["output"] = opts.clone();
    let changed = update(&w, "first", 1, first, 200).await;
    assert_eq!(changed["result"]["timelineUpdated"], true);
    let mut edit = timeline();
    edit["clips"][0]["durationMs"] = json!(450);
    edit["clips"][0]["nodeId"] = json!("");
    edit["clips"][0]["directMedia"] = json!({"storageKey":"resource:image","assetId":"foreign","id":"fake","localPath":"ignored"});
    edit["tracks"][0]["url"] = json!("ignored");
    update(&w, "edit", 2, edit.clone(), 200).await;
    let doc = w.read("scene").await;
    assert_eq!(doc["timeline"]["output"], opts);
    let direct = &doc["timeline"]["clips"][0]["directMedia"];
    assert_eq!(
        direct,
        &json!({"storageKey":"resource:image","id":"image","assetId":"still","kind":"image"})
    );
    assert_eq!(doc["timeline"]["tracks"][0]["order"], 2);
    assert!(doc["timeline"]["tracks"][0].get("url").is_none());
    assert_eq!(doc["timeline"]["clips"][0]["durationMs"], 450);
    for (op, node, key) in [
        ("foreign-node", "foreign", "resource:image"),
        ("unlinked", "", "resource:elsewhere"),
        ("mismatch", "frame", "resource:elsewhere"),
        ("raw-url", "", "https://other.invalid/clip"),
    ] {
        let mut forged = edit.clone();
        forged["clips"][0]["nodeId"] = json!(node);
        forged["clips"][0]["directMedia"] = json!({"storageKey":key,"assetId":"not_here"});
        update(&w, op, 3, forged, 403).await;
    }
    let mut invalid = edit.clone();
    invalid["output"] = json!({"width":1279,"height":720});
    update(&w, "odd", 3, invalid, 400).await;
    edit["output"] = Value::Null;
    update(&w, "clear", 3, edit.clone(), 200).await;
    assert!(w.read("scene").await["timeline"].get("output").is_none());
    sqlx::query("UPDATE canvas_projects SET payload_json=json_set(payload_json,'$.timeline.output.width',1279) WHERE id='scene'")
        .execute(w.db.pool()).await.unwrap();
    update(&w, "bad-saved", 4, timeline(), 200).await;
    assert!(w.read("scene").await["timeline"].get("output").is_none());
    sqlx::query("UPDATE assets SET payload_json='{}' WHERE id='still'")
        .execute(w.db.pool())
        .await
        .unwrap();
    update(&w, "revoked", 5, timeline(), 403).await;
}

#[tokio::test]
async fn timeline_only_imports_can_be_reused_but_cannot_change_resource() {
    let w = setup().await;
    let mut previous = timeline();
    let clip = &mut previous["clips"][0];
    clip["id"] = json!("timeline-media-import");
    clip["nodeId"] = clip["id"].clone();
    clip["directMedia"] =
        json!({"id":"still","assetId":"still","kind":"image","storageKey":"resource:image"});
    sqlx::query("UPDATE canvas_projects SET payload_json=? WHERE id='scene'")
        .bind(json!({"nodes":[],"timeline":previous}).to_string())
        .execute(w.db.pool())
        .await
        .unwrap();
    let edited = update(&w, "reuse", 1, previous.clone(), 200).await;
    assert_eq!(
        edited["result"]["timeline"]["clips"][0]["directMedia"]["id"],
        "image"
    );
    previous["clips"][0]["directMedia"] =
        json!({"storageKey":"resource:elsewhere","assetId":"not_here"});
    update(&w, "substitute", 2, previous, 403).await;
}

async fn query(app: &Router, path: &str, body: Option<Value>) -> Value {
    let req = if let Some(payload) = body {
        Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap()
    } else {
        Request::get(path).body(Body::empty()).unwrap()
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let raw = to_bytes(res.into_body(), 3 << 20).await.unwrap();
    assert_eq!(status.as_u16(), 200, "{}", String::from_utf8_lossy(&raw));
    let parsed: Value =
        serde_json::from_str(std::str::from_utf8(&raw).unwrap().lines().last().unwrap()).unwrap();
    if path.ends_with("chat") {
        assert_eq!(parsed["type"], "turn_end");
        parsed
    } else {
        parsed["data"].clone()
    }
}

#[tokio::test]
async fn chat_end_replay_and_history_only_show_owned_output_receipts() {
    let w = setup().await;
    update(&w, "first", 1, timeline(), 200).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::default());
    let count = requests.clone();
    let model=Router::new().route("/v1/chat/completions",post(move|Json(_):Json<Value>|async move{
        let calls=if count.fetch_add(1,Ordering::SeqCst)==0{
            ["canvas_timeline_render","canvas_project_export"].iter().map(|tool|json!({"id":tool,"type":"function",
                "function":{"name":tool,"arguments":json!({"expectedRevision":2}).to_string()}})).collect::<Vec<_>>()
        }else{vec![]};
        Json(json!({"choices":[{"message":{"role":"assistant","content":if calls.is_empty(){"完成"}else{""},
            "outputs":[{"taskId":"invented"}],"tool_calls":calls}}]}))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
    beeftv_core::model_config::save(w.db.data_dir(),json!({"textModel":"local::story","channels":[
        {"id":"local","enabled":true,"baseUrl":url,"models":["story"],"modelProfiles":[{"model":"story","capability":"text","protocol":"chat-completion"}]}
    ]}),1).unwrap();
    let app = assistant_ui::authenticated(w.app.clone(), w.db.data_dir(), None).await;
    let body = json!({"canvasId":"scene","requestId":"render-and-export","permissionMode":"canvas","message":"导出工程和成片"});
    let end = query(&app, "/api/assistant/chat", Some(body.clone())).await;
    let cards = end["outputs"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{end}");
    let task = cards.iter().find(|v| v["kind"] == "video").unwrap();
    let project = cards.iter().find(|v| v["kind"] == "project").unwrap();
    assert_eq!(task["sourceRevision"], 2);
    assert_eq!(project["sourceRevision"], 2);
    assert_eq!(project["fileName"], "画布.zip");
    let row = repo::get_task(w.db.pool(), &w.user, text(task, "taskId"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.task_type, "timeline_render");
    assert_eq!(row.project_id, "scene");
    let task_api = query(&app, &format!("/api/tasks/{}", row.id), None).await;
    assert_eq!(task_api["id"], row.id);
    let response = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/resources/{}/file",
                text(project, "resourceId")
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(
        to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .starts_with(b"PK")
    );
    let history = format!(
        "/api/assistant/history?canvasId=scene&sessionId={}",
        text(&end, "sessionId")
    );
    let turn = text(&end, "turnId");
    sqlx::query("UPDATE rs_assistant_turns SET output_json=json_set(output_json,'$.outputs',json('[{\"taskId\":\"invented\"}]')) WHERE id=?")
        .bind(turn).execute(w.db.pool()).await.unwrap();
    assert_eq!(
        query(&app, &history, None).await["turns"][0]["outputs"],
        end["outputs"]
    );
    assert_eq!(
        query(&app, "/api/assistant/chat", Some(body)).await["outputs"],
        end["outputs"]
    );
    for state in ["failed", "cancelled"] {
        sqlx::query("UPDATE rs_assistant_turns SET status=? WHERE id=?")
            .bind(state)
            .bind(turn)
            .execute(w.db.pool())
            .await
            .unwrap();
        let reopened = query(&app, &history, None).await;
        assert_eq!(reopened["turns"][0]["status"], state);
        assert_eq!(reopened["turns"][0]["outputs"], end["outputs"]);
    }
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    sqlx::query("UPDATE tasks SET client_operation_id='different' WHERE id=?")
        .bind(&row.id)
        .execute(w.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE resources SET upload_key=NULL WHERE id=?")
        .bind(text(project, "resourceId"))
        .execute(w.db.pool())
        .await
        .unwrap();
    assert_eq!(
        query(&app, &history, None).await["turns"][0]["outputs"],
        json!([])
    );
    assert!(
        beeftv_db::repo_operations::turn_outputs(
            w.db.pool(),
            "other",
            text(&end, "sessionId"),
            turn,
            false
        )
        .await
        .unwrap()
        .is_empty()
    );
    server.abort();
}
