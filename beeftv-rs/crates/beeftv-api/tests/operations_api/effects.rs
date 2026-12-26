use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn configure(w: &Workspace, url: &str) {
    beeftv_core::model_config::save(
        w.db.data_dir(),
        json!({
            "channels":[{"id":"local","baseUrl":url,"enabled":true,"apiKey":"fixture-not-public",
                "models":["draw","motion"],"modelProfiles":[
                    {"model":"draw","capability":"image","protocol":"openai-images"},
                    {"model":"motion","capability":"video","protocol":"openai-videos"}]}],
            "imageModel":"local::draw","videoModel":"local::motion"
        }),
        1,
    )
    .unwrap();
}
async fn serve(w: &Workspace) -> Arc<AtomicUsize> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(w, &format!("http://{}/v1", listener.local_addr().unwrap()));
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let app = Router::new().route(
        "/v1/images/generations",
        post(move |Json(p): Json<Value>| async move {
            requests.fetch_add(1, Ordering::SeqCst);
            assert_eq!(p["model"], "draw");
            Json(json!({"data":[{"b64_json":STANDARD.encode(png())}]}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    count
}

#[tokio::test]
async fn generation_uses_frozen_estimate_approval_and_queue_deduplication() {
    let w = Workspace::new().await;
    let calls = serve(&w).await;
    let caller = w.client("read-write", "caller").await;
    let ask = w.client("read-write", "ask").await;
    w.canvas(
        "c",
        json!([{"id":"a","type":"image","metadata":{"prompt":"雨","model":"local::draw"}},
        {"id":"b","type":"image","metadata":{"prompt":"月"}}]),
    )
    .await;
    let catalog = w
        .run(
            &caller,
            "model.catalog",
            "",
            json!({"capability":"image"}),
            200,
        )
        .await;
    assert!(!catalog.to_string().contains("fixture-not-public"));
    assert_eq!(
        catalog["result"]["channels"][0]["models"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let estimate = w
        .run(
            &caller,
            "generation.estimate",
            "",
            json!({"targets":[{"kind":"image","modelKey":"local::draw"}]}),
            200,
        )
        .await;
    assert_eq!(estimate["result"]["summary"]["unknown"], 1);
    let input = json!({"canvasId":"c","nodeIds":["a"],"kind":"image"});
    let proposal = w
        .run(&ask, "canvas.generation.propose", "", input.clone(), 200)
        .await;
    let p = &proposal["result"];
    let id = text(p, "proposalId");
    assert!(!id.is_empty());
    assert_eq!(p["targets"][0]["prompt"], "雨");
    assert_eq!(p["status"], "pending");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let params = p["nextAction"]["params"].clone();
    w.run(
        &ask,
        "canvas.generation.submit",
        "self",
        params.clone(),
        403,
    )
    .await;
    w.run(&caller, "canvas.generation.submit", "other", params, 403)
        .await;
    let approve = format!("/orders/{id}/approve");
    assert_eq!(w.send(&ask, &approve, Some(json!({}))).await.0, 403);
    let owner = w.owner();
    let pair = || w.send(&owner, &approve, Some(json!({})));
    let ((code, one), (other, two)) = tokio::join!(pair(), pair());
    assert_eq!((code, other), (200, 200), "{one} {two}");
    assert_eq!(one["data"]["taskIds"], two["data"]["taskIds"]);
    let tid = &one["data"]["taskIds"][0];
    let wait = w
        .run(
            &caller,
            "task.wait",
            "",
            json!({"taskId":tid,"canvasId":"c","nodeId":"a","timeoutMs":5000}),
            200,
        )
        .await;
    assert_eq!(wait["result"]["completed"], true, "{wait}");
    assert_eq!(wait["result"]["bound"], true);
    let task = w
        .run(&caller, "task.get", "", json!({"taskId":tid}), 200)
        .await;
    assert_eq!(task["result"]["status"], "succeeded");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let list = w
        .run(
            &caller,
            "canvas.generation.orders",
            "",
            json!({"canvasId":"c","status":"submitted"}),
            200,
        )
        .await;
    // 同一工作区中的其他客户端可以读取已绑定的素材，不能查看审批与费用明细。
    assert_eq!(list["result"]["total"], 0);
    let submitted = w
        .run(
            &ask,
            "canvas.generation.orders",
            "",
            json!({"canvasId":"c","status":"submitted"}),
            200,
        )
        .await;
    assert_eq!(submitted["result"]["total"], 1);
    assert_eq!(submitted["result"]["orders"][0]["proposalId"], id);
    assert_eq!(
        w.send(&owner, "/orders?canvasId=c", None).await.1["data"]["total"],
        1
    );
    let second = w
        .run(
            &caller,
            "canvas.generation.propose",
            "",
            json!({"canvasId":"c","nodeIds":["b"],"kind":"image"}),
            200,
        )
        .await;
    let pay = second["result"]["nextAction"]["params"].clone();
    let first = w
        .run(
            &caller,
            "canvas.generation.submit",
            "second",
            pay.clone(),
            200,
        )
        .await;
    let replay = w
        .run(&caller, "canvas.generation.submit", "second", pay, 200)
        .await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(first["result"]["taskIds"], replay["result"]["taskIds"]);
    let done = w
        .run(
            &caller,
            "task.wait",
            "",
            json!({"taskIds":first["result"]["taskIds"],"timeoutMs":5000}),
            200,
        )
        .await;
    assert_eq!(done["result"]["completed"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let original = repo::get_task(w.db.pool(), &w.user, tid.as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        original.client_operation_id,
        Some(format!("proposal:{id}:a"))
    );
    let redo = w
        .run(
            &ask,
            "canvas.generation.propose",
            "",
            json!({"canvasId":"c","nodeIds":["a"],"kind":"image"}),
            200,
        )
        .await;
    let redo_id = text(&redo["result"], "proposalId");
    let pending = w
        .run(
            &ask,
            "canvas.generation.regenerate",
            "redo-mark",
            redo["result"]["nextAction"]["params"].clone(),
            200,
        )
        .await;
    assert_eq!(pending["result"]["approvalRequired"], true);
    assert_eq!(pending["result"]["status"], "pending_approval");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let result = w
        .send(
            &owner,
            &format!("/orders/{redo_id}/approve"),
            Some(json!({})),
        )
        .await;
    assert_eq!(result.0, 200, "{}", result.1);
    let task_id = &result.1["data"]["taskIds"][0];
    assert_ne!(*task_id, *tid);
    let done = w
        .run(
            &ask,
            "task.wait",
            "",
            json!({"taskId":task_id,"timeoutMs":5000}),
            200,
        )
        .await;
    assert_eq!(done["result"]["completed"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn binding_history_latest_is_per_client_and_replay_keeps_later_edits() {
    let w = Workspace::new().await;
    let calls = serve(&w).await;
    let client = w.client("read-write", "auto").await;
    let other = w.client("read-write", "caller").await;
    w.canvas(
        "c",
        json!([{"id":"a","type":"image","metadata":{"prompt":"花园"}},
        {"id":"b","type":"image","metadata":{}},{"id":"x","type":"text","title":"原文"}]),
    )
    .await;
    let original = w
        .run(
            &client,
            "canvas.generation.submit",
            "first",
            json!({"canvasId":"c","nodeIds":["a"],"kind":"image"}),
            200,
        )
        .await;
    let task = original["result"]["taskIds"][0].as_str().unwrap();
    let done = w
        .run(
            &client,
            "task.wait",
            "",
            json!({"taskId":task,"timeoutMs":4500}),
            200,
        )
        .await;
    assert_eq!(done["result"]["completed"], true);
    let op = format!("attach-node:{task}:b:0");
    let p = json!({"canvasId":"c","nodeId":"b","taskId":task});
    let denied = w
        .run(&client, "canvas.task.bind", &op, p.clone(), 409)
        .await;
    assert_eq!(denied["reason"], "node_task_mismatch");
    let mut current = w.read("c").await;
    current["nodes"][1]["metadata"] = json!({"taskId":task,"status":"failed"});
    repo::update_canvas_project(
        w.db.pool(),
        &w.user,
        "c",
        None,
        Some(current.to_string()),
        current["revision"].as_i64(),
    )
    .await
    .unwrap();
    let bound = w
        .run(&client, "canvas.task.bind", &op, p.clone(), 200)
        .await;
    assert_eq!(bound["result"]["bindingStatus"], "bound");
    let resource = &bound["result"]["resourceId"];
    assert!(resource.as_str().is_some_and(|r| !r.is_empty()));
    w.run(&other,"canvas.node.update","later",json!({"canvasId":"c","expectedRevision":bound["revision"],"nodeId":"x","patch":{"title":"新文"}}),200).await;
    let undo = json!({"canvasId":"c","writeOpId":"latest"});
    let receipt = w
        .run(
            &client,
            "canvas.external.write.undo",
            "undo-latest",
            undo.clone(),
            200,
        )
        .await;
    assert_eq!(receipt["result"]["opId"], op);
    assert_eq!(
        w.run(
            &client,
            "canvas.external.write.undo",
            "undo-latest",
            undo,
            200
        )
        .await["replayed"],
        true
    );
    let replay = w.run(&[], "canvas.task.bind", &op, p.clone(), 200).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["result"]["bindingStatus"], "cleared");
    assert_eq!(replay["result"]["historical"]["resourceId"], *resource);
    assert_eq!(replay["result"]["canvas"]["nodes"][2]["title"], "新文");
    assert_eq!(replay["revision"], receipt["revision"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn auto_submission_cancel_and_stale_approval_do_not_repeat_generation() {
    let w = Workspace::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(&w, &format!("http://{}/v1", listener.local_addr().unwrap()));
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let mock = Router::new().route(
        "/v1/images/generations",
        post(move || async move {
            requests.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(60)).await;
            Json(json!({"data":[{"b64_json":STANDARD.encode(png())}]}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let client = w.client("read-write", "auto").await;
    let ask = w.client("read-write", "ask").await;
    w.canvas(
        "c",
        json!([{"id":"n","type":"image","metadata":{"composerContent":"城市"}}]),
    )
    .await;
    let request = json!({"canvasId":"c","kind":"image","nodeIds":["n"]});
    let approved = w
        .run(&ask, "canvas.generation.propose", "", request.clone(), 200)
        .await;
    let proposal = text(&approved["result"], "proposalId");
    w.run(
        &client,
        "canvas.node.configure",
        "changed",
        json!({"canvasId":"c","nodeId":"n","expectedRevision":1,
        "kind":"image","patch":{"prompt":"乡野","model":"local::draw"}}),
        200,
    )
    .await;
    let stale = w
        .send(
            &w.owner(),
            &format!("/orders/{proposal}/approve"),
            Some(json!({})),
        )
        .await;
    assert_eq!(stale.0, 409, "{}", stale.1);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let generate = || {
        w.run(
            &client,
            "canvas.generation.submit",
            "once",
            request.clone(),
            200,
        )
    };
    let (a, b) = tokio::join!(generate(), generate());
    assert_eq!(a["result"]["taskIds"], b["result"]["taskIds"]);
    for _ in 0..50 {
        if count.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let task = &a["result"]["taskIds"][0];
    let waiting = w
        .run(
            &client,
            "task.wait",
            "",
            json!({"taskId":task,"taskIds":["not-selected"],"timeoutMs":0}),
            200,
        )
        .await;
    assert_eq!(waiting["result"]["taskIds"], json!([task]));
    assert_eq!(waiting["result"]["pending"], true);
    assert_eq!(waiting["result"]["timedOut"], true);
    assert_eq!(waiting["result"]["completed"], false);
    let stopped = w
        .run(&client, "task.cancel", "stop", json!({"taskId":task}), 200)
        .await;
    assert_eq!(stopped["result"]["status"], "cancelled");
    let replay = w
        .run(&client, "task.cancel", "stop", json!({"taskId":task}), 200)
        .await;
    assert_eq!(replay["replayed"], true);
    let ended = w
        .run(
            &client,
            "task.wait",
            "",
            json!({"taskId":task,"timeoutMs":0}),
            200,
        )
        .await;
    assert_eq!(ended["result"]["failedTaskIds"], json!([task]));
    assert_eq!(ended["result"]["tasks"][0]["reason"], "cancelled");
    assert_eq!(ended["result"]["failed"], true);
}

#[tokio::test]
async fn storyboard_batch_is_atomic_and_preserves_manual_drafts() {
    let w = Workspace::new().await;
    configure(&w, "http://127.0.0.1:1/v1");
    w.canvas("c", json!([])).await;
    let owner = w.client("read-write", "caller").await;
    let input = json!({"canvasId":"c","expectedRevision":1,"script":{"title":"分镜","rows":[
        {"plotDescription":"镜一","imageGenerationPrompt":"雨","videoMotionPrompt":"移动","durationSeconds":8},
        {"plotDescription":"镜二","imageGenerationPrompt":"雪","videoMotionPrompt":"静止"}]},
        "image":{"model":"local::draw"},"video":{"model":"local::motion","generateAudio":"false"}});
    let created = w
        .run(&owner, "canvas.script.prepare", "plan", input.clone(), 200)
        .await;
    assert_eq!(created["revision"], 2);
    let result = &created["result"];
    let script = &result["nodeId"];
    let shot = &result["shots"][0]["rowId"];
    let image = &result["shots"][0]["imageNodeId"];
    let video = &result["shots"][0]["videoNodeId"];
    assert_eq!(result["shots"].as_array().unwrap().len(), 2);
    assert_eq!(result["createdEdgeIds"].as_array().unwrap().len(), 6);
    let draft = json!({"canvasId":"c","expectedRevision":2,"nodes":[
        {"nodeId":image,"kind":"image","patch":{"prompt":"保留手工稿"}},
        {"nodeId":"missing","kind":"video","patch":{"seconds":"6"}}]});
    w.run(
        &owner,
        "canvas.nodes.configure",
        "reject",
        draft.clone(),
        404,
    )
    .await;
    assert_eq!(w.read("c").await["revision"], 2);
    let mut batch = draft;
    batch["nodes"][1]["nodeId"] = video.clone();
    let patched = w
        .run(&owner, "canvas.nodes.configure", "ok", batch, 200)
        .await;
    assert_eq!(patched["revision"], 3);
    let row = w
        .run(
            &owner,
            "canvas.script.row.update",
            "edit",
            json!({"canvasId":"c","expectedRevision":3,"nodeId":script,
        "patches":[{"rowId":shot,"imageGenerationPrompt":"不应覆盖","videoMotionPrompt":"推镜"}]}),
            200,
        )
        .await;
    assert_eq!(row["result"]["syncedNodeIds"], json!([video]));
    assert_eq!(row["result"]["skippedNodeIds"], json!([image]));
    let data = w
        .run(
            &owner,
            "canvas.nodes.get",
            "",
            json!({"canvasId":"c","nodeIds":[image,video,"missing"]}),
            200,
        )
        .await;
    assert_eq!(
        data["result"]["nodes"][0]["metadata"]["composerContent"],
        "保留手工稿"
    );
    assert_eq!(
        data["result"]["nodes"][1]["metadata"]["composerContent"],
        "推镜"
    );
    assert_eq!(data["result"]["missingNodeIds"], json!(["missing"]));
    let append = w
        .run(
            &owner,
            "canvas.script.rows.append",
            "append",
            json!({"canvasId":"c","expectedRevision":4,
        "nodeId":script,"rows":[{"dialogue":"回来。","durationSeconds":5}]}),
            200,
        )
        .await;
    assert_eq!(append["result"]["rowCount"], 3);
    let remove = w
        .run(
            &owner,
            "canvas.script.row.remove",
            "remove",
            json!({"canvasId":"c","expectedRevision":5,
        "nodeId":script,"rowIds":[shot]}),
            200,
        )
        .await;
    assert_eq!(remove["result"]["rowCount"], 2);
    assert_eq!(
        remove["result"]["deletedEdgeIds"].as_array().unwrap().len(),
        2
    );
    let latest = w.read("c").await;
    assert_eq!(
        latest["nodes"][0]["metadata"]["storyboard"]["rows"][0]["shotNumber"],
        1
    );
    let undo = w
        .run(
            &owner,
            "canvas.external.write.undo",
            "undo",
            json!({"writeOpId":"remove","canvasId":"c"}),
            200,
        )
        .await;
    assert_eq!(undo["result"]["revision"], 7);
    assert_eq!(
        w.read("c").await["nodes"][0]["metadata"]["storyboard"]["rows"][0]["id"],
        *shot
    );
}

async fn ui(app: &Router, path: &str, body: Value) -> Value {
    let request = Request::post(format!("/api/assistant{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4 << 20).await.unwrap()).unwrap();
    assert!(status.is_success(), "{path} {data}");
    data["data"].clone()
}

#[tokio::test]
async fn host_discovery_follows_turn_permissions_and_group_undo() {
    let w = Workspace::new().await;
    let app = assistant_ui::authenticated(w.app.clone(), w.db.data_dir(), None).await;
    w.canvas("a", json!([{"id":"n","title":"before","type":"text"}]))
        .await;
    w.canvas("b", json!([])).await;
    let (readonly, r) = w.turn("a", "read-only").await;
    let (code, ops) = w.send(&r, "", None).await;
    assert_eq!(code, 200, "{ops}");
    assert!(
        ops["data"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["readOnly"] == true)
    );
    let patch = json!({"canvasId":"a","nodeId":"n","expectedRevision":1,"patch":{"title":"new"}});
    w.run(&r, "canvas.node.update", "denied", patch.clone(), 403)
        .await;
    repo_turns::finish(w.db.pool(), &readonly, "completed", &json!({}))
        .await
        .unwrap();
    assert_eq!(w.send(&r, "", None).await.0, 403);
    let (turn, h) = w.turn("a", "canvas").await;
    let (_, ops) = w.send(&h, "", None).await;
    assert!(
        ops["data"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["id"] != "canvas.search" && v["id"] != "canvas.create")
    );
    w.run(&h, "canvas.get", "", json!({"canvasId":"b"}), 403)
        .await;
    w.run(&h, "canvas.node.update", "edit1", patch, 200).await;
    w.run(
        &h,
        "canvas.node.move",
        "edit2",
        json!({"canvasId":"a","nodeId":"n","expectedRevision":2,"position":{"x":24,"y":72}}),
        200,
    )
    .await;
    assert_eq!(
        w.send(&[], "/external-writes", None).await.1["data"]["writes"],
        json!([])
    );
    repo_turns::finish(w.db.pool(), &turn, "completed", &json!({}))
        .await
        .unwrap();
    let receipt = ui(
        &app,
        &format!("/turns/{}/undo", turn.id),
        json!({"canvasId":"a"}),
    )
    .await;
    assert_eq!(receipt["undone"], true);
    assert_eq!(receipt["opIds"].as_array().unwrap().len(), 2);
    let doc = w.read("a").await;
    assert_eq!(doc["nodes"][0]["title"], "before");
    assert!(doc["nodes"][0]["position"].is_null());
    let (_, full) = w.turn("a", "full-access").await;
    let list = w.send(&full, "", None).await.1;
    assert!(
        list["data"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "canvas.search")
    );
}

#[tokio::test]
async fn approved_production_waits_for_materialized_before_submitting_child_once() {
    let w = Workspace::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure(&w, &format!("http://{}/v1", listener.local_addr().unwrap()));
    let submissions = Arc::new(AtomicUsize::new(0));
    let first = submissions.clone();
    let second = submissions.clone();
    let mock = Router::new()
        .route(
            "/v1/images/generations",
            post(move || async move {
                assert_eq!(first.fetch_add(1, Ordering::SeqCst), 0);
                Json(json!({"data":[{"b64_json":STANDARD.encode(png())}]}))
            }),
        )
        .route(
            "/v1/images/edits",
            post(move |body: axum::body::Bytes| async move {
                let file = png();
                assert!(body.windows(file.len()).any(|w| w == file));
                assert_eq!(second.fetch_add(1, Ordering::SeqCst), 1);
                Json(json!({"data":[{"b64_json":STANDARD.encode(png())}]}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let app = assistant_ui::authenticated(w.app.clone(), w.db.data_dir(), None).await;
    w.canvas("c",json!([{"id":"a","type":"image","metadata":{"prompt":"第一镜"}},{"id":"b","type":"image","metadata":{"prompt":"第二镜"}}])).await;
    let client = w.client("read-write", "caller").await;
    w.run(
        &client,
        "canvas.edge.create",
        "connect",
        json!({"canvasId":"c","fromNodeId":"a","toNodeId":"b","expectedRevision":1}),
        200,
    )
    .await;
    let (turn, actor) = w.turn("c", "canvas").await;
    let proposal = w
        .run(
            &actor,
            "canvas.generation.propose",
            "",
            json!({"canvasId":"c","kind":"image","nodeIds":["a"],"productionNodeIds":["a","b"]}),
            200,
        )
        .await;
    let id = text(&proposal["result"], "proposalId");
    let args = json!({"canvasId":"c","proposalId":id,"kind":"image","nodeIds":["a"]});
    w.run(&actor, "canvas.generation.submit", "self", args, 403)
        .await;
    let approve = format!("/orders/{id}/approve");
    assert_eq!(w.send(&w.owner(), &approve, Some(json!({}))).await.0, 403);
    repo_turns::finish(
        w.db.pool(),
        &turn,
        "completed",
        &json!({"reply":"等待确认"}),
    )
    .await
    .unwrap();
    let receipt = ui(&app, &format!("/generation-orders/{id}/approve"), json!({})).await;
    assert_eq!(receipt["taskIds"].as_array().unwrap().len(), 1);
    let mut order = Value::Null;
    for _ in 0..120 {
        order = beeftv_db::repo_operations::order(w.db.pool(), &w.user, id)
            .await
            .unwrap();
        if order["taskIds"]
            .as_array()
            .is_some_and(|ids| ids.len() == 2)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert_eq!(order["submittedNodeIds"], json!(["a", "b"]), "{order}");
    let final_tasks = w
        .run(
            &client,
            "task.wait",
            "",
            json!({"taskIds":order["taskIds"],"timeoutMs":4500}),
            200,
        )
        .await;
    assert_eq!(final_tasks["result"]["completed"], true, "{final_tasks}");
    assert_eq!(submissions.load(Ordering::SeqCst), 2);
}
