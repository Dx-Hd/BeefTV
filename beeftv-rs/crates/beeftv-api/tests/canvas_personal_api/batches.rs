use super::*;

const URL: &str = "/task-batches/scene-a";

#[tokio::test]
async fn single_node_projection_is_only_for_adjacent_committed_revisions() {
    let f = Fixture::new().await;
    f.resource(&f.owner, "verified").await;
    let (mut doc, req) = make(2);
    f.canvas("drawing", doc.clone()).await;
    let receipt = f.api(Method::POST, URL, req).await;
    let mut bodies = vec![];
    for i in 0..2 {
        let id = receipt["tasks"][i]["id"].as_str().unwrap();
        doc["nodes"][i]["metadata"]["taskId"] = json!(id);
        doc["nodes"][i]["metadata"]["taskErrorCode"] = json!("DELIVERY_PENDING");
        doc["nodes"][i]["metadata"]["taskFailureDiagnostics"] =
            json!({"reason":"delivery_pending"});
        doc["nodes"][i]["metadata"]["generationErrorSummary"] = json!("正在交付");
        let source = json!({"mode":"image","images":[{"storageKey":"resource:verified","url":"/api/resources/verified/file"}]});
        sqlx::query(
            "UPDATE tasks SET status='succeeded',stage='completed',result_json=? WHERE id=?",
        )
        .bind(source.to_string())
        .bind(id)
        .execute(f.db.pool())
        .await
        .unwrap();
        bodies.push(json!({"opId":format!("attach-node:{id}:node-{i}:0"),"projectionRevision":2,
            "params":{"canvasId":"drawing","taskId":id,"nodeId":format!("node-{i}"),"outputIndex":0}}));
    }
    f.canvas("drawing", doc).await;
    let path = "/ops/canvas.task.bind";
    let first = f.api(Method::POST, path, bodies[0].clone()).await;
    assert_eq!(first["result"]["projectionRevision"], 2);
    assert_eq!(first["result"]["revision"], 3);
    assert_eq!(
        first["result"]["node"]["metadata"]["storageKey"],
        "resource:verified"
    );
    let meta = &first["result"]["node"]["metadata"];
    assert_eq!(meta["taskOutcome"]["phase"], "ready");
    assert!(meta.get("taskErrorCode").is_none());
    assert!(meta.get("taskFailureDiagnostics").is_none());
    assert!(meta.get("generationErrorSummary").is_none());
    assert!(first["result"].get("canvas").is_none());
    let stale = f.api(Method::POST, path, bodies[1].clone()).await;
    assert_eq!(stale["result"]["canvas"]["revision"], 4);
    assert!(stale["result"].get("projectionRevision").is_none());
    bodies[0]
        .as_object_mut()
        .unwrap()
        .remove("projectionRevision");
    let again = f.api(Method::POST, path, bodies[0].clone()).await;
    assert_eq!(again["replayed"], true);
    assert_eq!(again["result"]["canvas"]["revision"], 4);
    assert_eq!(
        again["result"]["canvas"]["nodes"][1]["metadata"]["storageKey"],
        "resource:verified"
    );
}

fn make(n: usize) -> (Value, Value) {
    let mut targets = vec![];
    let mut nodes = vec![];
    let mut entries = vec![];
    for i in 0..n {
        let item = format!("row-{i}");
        let node = format!("node-{i}");
        let op = format!("batch:scene-a:{i}");
        targets.push(json!({"id":item,"nodeId":node,"status":"waiting"}));
        nodes.push(json!({"id":node,"type":"image","metadata":{"generationSubmissionState":"submitting","taskClientOperationId":op,"taskBatchId":"scene-a"}}));
        entries.push(json!({"itemId":item,"nodeId":node,"task":{"type":"canvas_image","projectId":"drawing","operation":"image",
            "model":"fixture","prompt":format!("scene {i}"),"input":{"mode":"image",
            "metadata":{"clientOperationId":op,"sourceNodeId":node,"nodeId":node}}}}));
    }
    nodes.push(json!({"id":"script","type":"script","metadata":{"generationBatches":[{"id":"scene-a",
        "sourceNodeId":"script","projectId":"drawing","mode":"storyboard_image","status":"queued","concurrency":2,"items":targets}]}}));
    (
        json!({"title":"drawing","nodes":nodes,"connections":[]}),
        json!({"projectId":"drawing","sourceNodeId":"script","concurrency":2,"items":entries}),
    )
}

#[tokio::test]
async fn admitted_batch_can_pause_replay_restart_and_stop_only_undispatched_items() {
    let f = Fixture::new().await;
    let (doc, req) = make(100);
    f.canvas("drawing", doc).await;
    let (a, b) = tokio::join!(
        f.api(Method::POST, URL, req.clone()),
        f.api(Method::POST, URL, req.clone())
    );
    assert_eq!(a["tasks"], b["tasks"]);
    assert_eq!(a["tasks"].as_array().unwrap().len(), 100);
    let mut changed = req.clone();
    changed["items"][3]["task"]["prompt"] = json!("cannot replace");
    assert_eq!(
        f.call(Method::POST, URL, changed).await.0,
        StatusCode::CONFLICT
    );
    let pool = f.db.pool();
    assert!(
        repo::list_tasks(pool, &f.owner, None, true, 500)
            .await
            .unwrap()
            .is_empty()
    );
    let first = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    let second = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert!(repo::claim_next_queued_task(pool).await.unwrap().is_none());
    let control = format!("{URL}/control");
    let act =
        |action: &str, rev: i64| json!({"projectId":"drawing","revision":rev,"action":action});
    assert_eq!(
        f.api(Method::POST, &control, act("pause", 1)).await["state"],
        "paused"
    );
    sqlx::query("UPDATE tasks SET provider_request_id='already-paid' WHERE id=?")
        .bind(&first.id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(repo::requeue_interrupted_tasks(pool).await.unwrap(), 1);
    let original = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert_eq!(original.id, first.id);
    assert_eq!(original.provider_request_id, "already-paid");
    assert!(repo::claim_next_queued_task(pool).await.unwrap().is_none());
    let uncertain = repo::get_task(pool, &f.owner, &second.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(uncertain.error_code, "SUBMISSION_UNKNOWN");
    assert_eq!(uncertain.outcome.as_ref().unwrap().regenerate, "blocked");
    let retry = json!({"projectId":"drawing","revision":2,"action":"retry","failed":{(second.id.clone()):uncertain.updated_at}});
    assert_eq!(
        f.call(Method::POST, &control, retry).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.call(Method::POST, &control, act("resume", 1)).await.0,
        StatusCode::CONFLICT
    );
    f.api(Method::POST, &control, act("resume", 2)).await;
    let third = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert_ne!(third.id, first.id);
    let stop = f.api(Method::POST, &control, act("stop", 3)).await;
    assert_eq!(stop["state"], "stopped");
    let list = repo::list_tasks(pool, &f.owner, Some("drawing"), false, 500)
        .await
        .unwrap();
    assert_eq!(list.len(), 100);
    assert_eq!(list.iter().filter(|t| t.status == "running").count(), 2);
    assert_eq!(
        list.iter()
            .filter(|t| t.status == "cancelled" && t.attempts == 0)
            .count(),
        97
    );
    assert!(repo::claim_next_queued_task(pool).await.unwrap().is_none());
    let observed = f
        .api(
            Method::POST,
            &format!("{URL}/changes"),
            json!({"projectId":"drawing"}),
        )
        .await;
    assert_eq!(observed["total"], 100);
    assert!(
        observed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["outcome"].is_object())
    );
    let known: Value = observed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| {
            (
                task["id"].as_str().unwrap().to_owned(),
                task["updatedAt"].clone(),
            )
        })
        .collect();
    let same = f
        .api(
            Method::POST,
            &format!("{URL}/changes"),
            json!({"projectId":"drawing","known":known}),
        )
        .await;
    assert_eq!(same["tasks"], json!([]));
    assert!(
        repo::task_batches::changes(pool, "other", "scene-a", "drawing", &Default::default())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn resume_cursor_limits_responses_and_falls_back_to_owned_receipts() {
    let f = Fixture::new().await;
    let (doc, req) = make(132);
    f.canvas("drawing", doc).await;
    f.api(Method::POST, URL, req).await;
    let path = format!("{URL}/changes");
    let observe = |body: Value| f.api(Method::POST, &path, body);
    let start = observe(json!({"projectId":"drawing"})).await;
    assert_eq!(start["more"], true);
    assert!(start["cursor"].is_null());
    let known: Value = start["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| {
            (
                task["id"].as_str().unwrap().to_owned(),
                task["updatedAt"].clone(),
            )
        })
        .collect();
    assert_eq!(known.as_object().unwrap().len(), 128);
    let last = observe(json!({"projectId":"drawing","known":known})).await;
    assert_eq!(last["tasks"].as_array().unwrap().len(), 4);
    let cursor = last["cursor"].as_str().unwrap();
    let query = json!({"projectId":"drawing","cursor":cursor});
    let same = observe(query.clone()).await;
    assert_eq!(same["cursorReset"], false);
    assert_eq!(same["tasks"], json!([]));
    let task = repo::claim_next_queued_task(f.db.pool())
        .await
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        let delta = observe(query.clone()).await;
        assert_eq!(delta["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(delta["tasks"][0]["id"], task.id);
        assert_eq!(delta["links"][0]["taskId"], task.id);
    }
    let lost =
        observe(json!({"projectId":"drawing","cursor":"expired-or-restarted","waitMs":15000}))
            .await;
    assert_eq!(lost["cursorReset"], true);
    assert_eq!(lost["more"], true);
    assert_eq!(lost["tasks"].as_array().unwrap().len(), 128);
    assert_eq!(
        f.call(
            Method::POST,
            &path,
            json!({"projectId":"different","cursor":cursor})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.call(
            Method::POST,
            &path,
            json!({"projectId":"drawing","cursor":cursor,"known":known})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn invalid_last_item_is_atomic_then_retry_uses_only_allowed_failed_receipts() {
    let f = Fixture::new().await;
    let (doc, req) = make(3);
    f.canvas("drawing", doc).await;
    let pool = f.db.pool();
    for (key, value) in [
        ("itemId", json!("not-approved")),
        ("nodeId", json!("node-0")),
    ] {
        let mut wrong = req.clone();
        wrong["items"][2][key] = value;
        assert!(!f.call(Method::POST, URL, wrong).await.0.is_success());
    }
    let mut higher = req.clone();
    higher["concurrency"] = json!(10);
    assert_eq!(
        f.call(Method::POST, URL, higher).await.0,
        StatusCode::CONFLICT
    );
    let mut swapped = req.clone();
    swapped["items"][2]["itemId"] = json!("row-0");
    swapped["items"][2]["nodeId"] = json!("node-0");
    swapped["items"][2]["task"]["input"]["metadata"]["sourceNodeId"] = json!("node-0");
    assert_eq!(
        f.call(Method::POST, URL, swapped).await.0,
        StatusCode::CONFLICT
    );
    let mut wrong_mode = req.clone();
    wrong_mode["items"][1]["task"]["input"]["mode"] = json!("video");
    assert_eq!(
        f.call(Method::POST, URL, wrong_mode).await.0,
        StatusCode::BAD_REQUEST
    );
    for key in ["wf:private-id", "canvas-workflow:private", "batch:private"] {
        let task = json!({"type":"canvas_image","clientOperationId":key,"input":{"mode":"image"}});
        assert_eq!(
            f.call(Method::POST, "/tasks", task).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut team = req.clone();
    team["items"][1]["task"]["type"] = json!("team_image");
    assert_eq!(
        f.call(Method::POST, URL, team).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tasks")
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
    f.api(Method::POST, URL, req).await;
    let task = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    let second = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    sqlx::query("UPDATE tasks SET status='failed',stage='request_not_sent',error_code='REQUEST_NOT_SENT' WHERE id=?")
        .bind(&task.id).execute(pool).await.unwrap();
    let control = format!("{URL}/control");
    let direct = format!("/tasks/{}/retry", task.id);
    assert_eq!(
        f.call(Method::POST, &direct, Value::Null).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.call(
            Method::POST,
            &format!("{direct}?expectedUpdatedAt=stale"),
            Value::Null
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut retry = json!({"projectId":"drawing","revision":1,"action":"retry","failed":{(task.id.clone()):task.updated_at}});
    let mut wrong = retry.clone();
    wrong["failed"][&second.id] = json!(second.updated_at);
    assert_eq!(
        f.call(Method::POST, &control, wrong).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        repo::get_task(pool, &f.owner, &task.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "failed"
    );
    f.api(Method::POST, &control, retry.clone()).await;
    assert_eq!(
        f.call(Method::POST, &control, retry.clone()).await.0,
        StatusCode::CONFLICT
    );
    let again = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert_eq!(again.id, task.id);
    assert_eq!(again.attempts, 2);
    retry["revision"] = json!(2);
    assert_eq!(
        f.call(Method::POST, &control, retry).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn legacy_operation_index_keeps_ambiguous_keys_and_malformed_history_isolated() {
    let f = Fixture::new().await;
    let pool = f.db.pool();
    for (id, owner, key, payload) in [
        ("bad", &f.owner, None, "invalid"),
        (
            "legacy",
            &f.owner,
            None,
            r#"{"metadata":{"clientOperationId":"old-operation"}}"#,
        ),
        ("other", &"other".to_owned(), Some("old-operation"), "{}"),
    ] {
        sqlx::query("INSERT INTO tasks(id,user_id,status,client_operation_id,input_json,created_at,updated_at) VALUES(?,?,'succeeded',?,?,'1','1')")
            .bind(id).bind(owner).bind(key).bind(payload).execute(pool).await.unwrap();
    }
    assert_eq!(
        repo::task_by_operation(pool, &f.owner, "old-operation")
            .await
            .unwrap()
            .unwrap()
            .id,
        "legacy"
    );
    sqlx::query("UPDATE tasks SET user_id=? WHERE id='other'")
        .bind(&f.owner)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        repo::task_by_operation(pool, &f.owner, "old-operation").await,
        Err(beeftv_db::DbError::Conflict(_))
    ));
    assert!(
        repo::task_by_operation(pool, &f.owner, "absent-operation")
            .await
            .unwrap()
            .is_none()
    );
}
