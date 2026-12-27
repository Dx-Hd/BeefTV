use super::*;
use axum::{
    Json,
    body::Bytes,
    extract::Path,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::Cursor,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn png(i: usize) -> Vec<u8> {
    let image = image::DynamicImage::ImageRgb8(image::ImageBuffer::from_pixel(
        4,
        3,
        image::Rgb([i as u8, 35, 68]),
    ));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[derive(Default)]
struct Calls {
    generation: Mutex<Vec<Value>>,
    edits: Mutex<Vec<Bytes>>,
    interrupted: AtomicUsize,
}

async fn upstream(db: &Database) -> Arc<Calls> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    beeftv_core::model_config::save(db.data_dir(),json!({
        "imageModel":"local::draw",
        "channels":[{"id":"local","enabled":true,"baseUrl":format!("{base}/v1"),
        "models":["draw"],"modelProfiles":[{"model":"draw","capability":"image","protocol":"openai-images"}]}]
    }),1).unwrap();
    let calls = Arc::new(Calls::default());
    let (generate, edits, files) = (calls.clone(), calls.clone(), calls.clone());
    let app = Router::new()
        .route(
            "/v1/images/generations",
            post(move |Json(input): Json<Value>| async move {
                generate.generation.lock().unwrap().push(input.clone());
                let count = if input["prompt"] == "unexpected" {
                    2
                } else {
                    input["n"].as_u64().unwrap_or(1) as usize
                };
                let items: Vec<Value> = (0..count)
                    .map(|index| {
                        if input["prompt"] == "recover" {
                            json!({"url":format!("{base}/media/{index}")})
                        } else {
                            json!({"b64_json":STANDARD.encode(png(index))})
                        }
                    })
                    .collect();
                Json(json!({"data":items}))
            }),
        )
        .route(
            "/v1/images/edits",
            post(move |body: Bytes| async move {
                edits.edits.lock().unwrap().push(body);
                Json(json!({"data":[{"b64_json":STANDARD.encode(png(99))}]}))
            }),
        )
        .route(
            "/media/{number}",
            get(move |Path(number): Path<usize>| async move {
                let fail = number == 0 && files.interrupted.fetch_add(1, Ordering::SeqCst) == 0;
                if fail {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [("content-type", "text/plain")],
                        Vec::new(),
                    )
                } else {
                    (StatusCode::OK, [("content-type", "image/png")], png(number))
                }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    calls
}

fn definition(prompt: &str, count: usize, downstream: bool) -> Value {
    let mut graph = json!({"version":1,"nodes":[
        {"id":"gen","role":"operation","title":"生成","mediaType":"image","operationId":"generate.image","operationVersion":1,
        "config":{"prompt":prompt,"modelOption":"local::draw","count":count}},
        {"id":"pick","role":"operation","title":"选图","mediaType":"image","operationId":"image.select","operationVersion":1}
    ],"edges":[{"fromNodeId":"gen","toNodeId":"pick","fromPort":"output","toPort":"images"}],
       "outputNodeIds":["pick"]});
    if downstream {
        graph["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"edit","role":"generation","mediaType":"image",
          "title":"编辑","config":{"modelOption":"local::draw","prompt":"edit"}}));
        graph["edges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"fromNodeId":"pick","toNodeId":"edit","toPort":"referenceImages"}));
        graph["outputNodeIds"] = json!(["edit"]);
    }
    graph
}

async fn create(app: &Router, graph: Value) -> String {
    let (status, body) = send_json(
        app,
        Method::POST,
        "/api/canvas-workflows",
        Some(json!({"name":"选图","definition":graph})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    format!(
        "/api/canvas-workflows/{}/runs",
        body["data"]["id"].as_str().unwrap()
    )
}

async fn start(app: &Router, graph: Value) -> String {
    let path = create(app, graph).await;
    let (status, body) = send_json(
        app,
        Method::POST,
        &path,
        Some(json!({"templateRevision":1,"clientOperationId":Uuid::new_v4().to_string(),"inputs":{}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    format!(
        "/api/canvas-workflow-runs/{}",
        body["data"]["id"].as_str().unwrap()
    )
}

async fn wait(app: &Router, run: &str, target: &str) -> Value {
    for _ in 0..180 {
        let (status, body) = send_json(app, Method::GET, run, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let result = &body["data"];
        let found = if target == "waiting_selection" {
            result["status"] == "running"
                && result["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["status"] == target)
        } else {
            result["status"] == target
        };
        if found {
            return result.clone();
        }
        assert!(
            matches!(result["status"].as_str(), Some("running" | "queued")),
            "unexpected result: {result}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (_, status) = send_json(app, Method::GET, run, None).await;
    panic!("workflow did not reach {target}: {status}");
}

async fn choose(app: &Router, run: &str, image: &Value) -> (StatusCode, Value) {
    send_json(
        app,
        Method::POST,
        &format!("{run}/select-image"),
        Some(json!({"nodeId":"pick","resourceId":image})),
    )
    .await
}

#[tokio::test]
async fn concurrent_selection_submits_only_the_chosen_original_image() {
    let (app, db, owner) = setup_app().await;
    let calls = upstream(&db).await;
    let path = create(&app, definition("draw", 4, true)).await;
    let start = || {
        send_json(
            &app,
            Method::POST,
            &path,
            Some(json!({"clientOperationId":"one","templateRevision":1,"inputs":{}})),
        )
    };
    let ((a, body), (b, repeat)) = tokio::join!(start(), start());
    assert_eq!((a, b), (StatusCode::OK, StatusCode::OK), "{body} {repeat}");
    assert_eq!(body["data"]["id"], repeat["data"]["id"]);
    let (conflict, _) = send_json(
        &app,
        Method::POST,
        &path,
        Some(json!({"clientOperationId":"one","inputs":{"other":{"text":"x"}}})),
    )
    .await;
    assert_eq!(conflict, StatusCode::CONFLICT);
    let run = format!(
        "/api/canvas-workflow-runs/{}",
        body["data"]["id"].as_str().unwrap()
    );
    let waiting = wait(&app, &run, "waiting_selection").await;
    let options = waiting["steps"][1]["candidates"].as_array().unwrap();
    assert_eq!(options.len(), 4);
    assert_eq!(waiting["steps"][2]["status"], "pending");
    assert!(waiting["steps"][0].get("resourceId").is_none());
    assert_eq!(calls.generation.lock().unwrap().len(), 1);
    assert!(calls.edits.lock().unwrap().is_empty());
    assert_eq!(
        choose(&app, &run, &json!("not-a-candidate")).await.0,
        StatusCode::BAD_REQUEST
    );
    let winner = &options[2]["resourceId"];
    let ((s1, one), (s2, two)) = tokio::join!(choose(&app, &run, winner), choose(&app, &run, winner));
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK), "{one} {two}");
    assert_eq!(one["data"]["steps"][1]["outputIndex"], 2);
    assert_eq!(
        choose(&app, &run, &options[1]["resourceId"]).await.0,
        StatusCode::CONFLICT
    );
    let final_run = wait(&app, &run, "succeeded").await;
    assert_eq!(final_run["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(final_run["outputs"][0]["nodeId"], "edit");
    assert_eq!(choose(&app, &run, winner).await.0, StatusCode::OK);
    let task = repo::get_task(
        db.pool(),
        &owner,
        final_run["steps"][2]["taskId"].as_str().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let input: Value = serde_json::from_str(&task.input_json).unwrap();
    assert_eq!(input["referenceImages"].as_array().unwrap().len(), 1);
    assert_eq!(input["referenceImages"][0]["resourceId"], *winner);
    assert_eq!(
        send_json(&app, Method::POST, &format!("{run}/cancel"), Some(json!({})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let edits = calls.edits.lock().unwrap();
    assert_eq!(edits.len(), 1);
    for index in 0..4 {
        let bytes = png(index);
        assert_eq!(edits[0].windows(bytes.len()).any(|w| w == bytes), index == 2);
    }
}

#[tokio::test]
async fn singleton_auto_selects_terminal_keeps_every_image_and_invalid_edges_fail() {
    let (app, db, _) = setup_app().await;
    let calls = upstream(&db).await;
    let single = start(&app, definition("one", 1, false)).await;
    let done = wait(&app, &single, "succeeded").await;
    assert_eq!(done["steps"][0]["resourceId"], done["outputs"][0]["resourceId"]);
    assert_eq!(done["outputs"][0]["nodeId"], "pick");
    let mut graph = definition("eight", 8, false);
    graph["nodes"].as_array_mut().unwrap().truncate(1);
    graph["edges"] = json!([]);
    graph["outputNodeIds"] = json!(["gen"]);
    let terminal = start(&app, graph).await;
    let done = wait(&app, &terminal, "succeeded").await;
    assert_eq!(done["outputs"].as_array().unwrap().len(), 8);
    for i in 0..8 {
        assert_eq!(done["outputs"][i]["outputIndex"], i)
    }
    let original = &done["steps"][0]["taskId"];
    let mut reused = definition("ignored", 1, false);
    reused["nodes"][0] =
        json!({"id":"gen","mediaType":"image","role":"generation","sourceTaskId":original});
    let other = router(&db, "other");
    assert_eq!(
        send_json(
            &other,
            Method::POST,
            "/api/canvas-workflows/validate",
            Some(json!({"definition":reused}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let new_run = start(&app, reused.clone()).await;
    let waiting = wait(&app, &new_run, "waiting_selection").await;
    assert_eq!(waiting["steps"][1]["candidates"].as_array().unwrap().len(), 8);
    assert_eq!(
        choose(
            &other,
            &new_run,
            &waiting["steps"][1]["candidates"][1]["resourceId"]
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(calls.generation.lock().unwrap()[2]["n"], 8);
    let cancelled = send_json(&app, Method::POST, &format!("{new_run}/cancel"), Some(json!({}))).await;
    assert_eq!(cancelled.1["data"]["steps"][1]["status"], "cancelled");
    assert_eq!(
        choose(
            &app,
            &new_run,
            &waiting["steps"][1]["candidates"][1]["resourceId"]
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send_json(&app, Method::POST, &format!("{new_run}/retry"), Some(json!({"expectedVersion":cancelled.1["data"]["version"]})))
            .await
            .0,
        StatusCode::OK
    );
    let resumed = wait(&app, &new_run, "waiting_selection").await;
    assert_eq!(
        resumed["steps"][1]["candidates"],
        waiting["steps"][1]["candidates"]
    );
    assert_eq!(calls.generation.lock().unwrap().len(), 3);
    reused["nodes"][1]["operationId"] = json!("generate.image");
    reused["edges"][0]["toPort"] = json!("referenceImages");
    let validate = |graph| {
        send_json(
            &app,
            Method::POST,
            "/api/canvas-workflows/validate",
            Some(json!({"definition":graph})),
        )
    };
    assert_eq!(validate(reused.clone()).await.0, StatusCode::BAD_REQUEST);
    reused["nodes"][0] = definition("unexpected", 1, false)["nodes"][0].clone();
    let unexpected = start(&app, reused).await;
    let failed = wait(&app, &unexpected, "failed").await;
    assert!(failed["error"].as_str().unwrap().contains("选择图片"));
    assert!(calls.edits.lock().unwrap().is_empty());
    let mut invalid = definition("ignored", 1, false);
    invalid["edges"][0]["toPort"] = json!("not-images");
    assert_eq!(validate(invalid).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn incomplete_delivery_retries_the_original_task_without_regenerating() {
    let (app, db, owner) = setup_app().await;
    let calls = upstream(&db).await;
    let path = start(&app, definition("recover", 2, false)).await;
    let failed = wait(&app, &path, "failed").await;
    let task_id = failed["steps"][0]["taskId"].as_str().unwrap();
    let task = repo::get_task(db.pool(), &owner, task_id).await.unwrap().unwrap();
    assert_eq!(task.error_code, "DELIVERY_PENDING");
    let partial: Value = serde_json::from_str(&task.result_json).unwrap();
    assert_eq!(partial["deliverySlots"], json!([1]));
    let retry_path = format!("{path}/retry");
    let retry = || send_json(&app, Method::POST, &retry_path, Some(json!({"expectedVersion":failed["version"]})));
    let ((a, _), (b, _)) = tokio::join!(retry(), retry());
    assert_ne!(a == StatusCode::OK, b == StatusCode::OK);
    let waiting = wait(&app, &path, "waiting_selection").await;
    assert_eq!(waiting["steps"][0]["taskId"], task_id);
    let later = &waiting["steps"][1]["candidates"][1];
    assert_eq!(later["outputIndex"], 1);
    assert_eq!(later["resourceId"], partial["outputs"][0]["resourceId"]);
    assert_eq!(
        choose(&app, &path, &later["resourceId"]).await.1["data"]["outputs"][0]["resourceId"],
        later["resourceId"]
    );
    assert_eq!(calls.generation.lock().unwrap().len(), 1);
}

async fn insert_resource(db: &Database, owner: &str, id: &str) {
    repo::create_resource(
        db.pool(),
        owner,
        repo::CreateResourceInput {
            id: Some(id.into()),
            kind: "image".into(),
            provider: "local".into(),
            object_key: format!("{id}.png"),
            public_url: String::new(),
            mime_type: "image/png".into(),
            size: 64,
            width: 4,
            height: 3,
            duration_ms: 0,
            etag: String::new(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn restarting_reconciles_stable_task_receipt_and_preserves_original_slots() {
    let path = std::env::temp_dir().join(format!("beeftv-wf-api-{}", Uuid::new_v4()));
    let config = DbConfig::from_data_dir(&path);
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    for id in ["first", "second", "third"] {
        insert_resource(&db, &owner, id).await;
    }
    let graph = definition("archived", 3, false);
    let wf = repo::create_workflow_with_definition(
        db.pool(),
        &owner,
        "恢复".into(),
        "".into(),
        graph.to_string(),
    )
    .await
    .unwrap();
    let row = repo::create_workflow_run_with_op(
        db.pool(),
        &owner,
        Some("old".into()),
        &wf.id,
        1,
        wf.name,
        graph.to_string(),
        json!({"steps":[{"nodeId":"gen","status":"running"},{"nodeId":"pick","status":"pending"}],
           "inputs":{},"outputs":[]})
        .to_string(),
        "running".into(),
    )
    .await
    .unwrap();
    let task = repo::create_task(
        db.pool(),
        &owner,
        repo::CreateTaskInput {
            project_id: String::new(),
            client_operation_id: Some(repo::workflow_runs::step_operation(&row.id, "gen")),
            task_type: "canvas_image".into(),
            prompt: "archived".into(),
            operation: "generate.image".into(),
            provider: "local".into(),
            model: "draw".into(),
            input_json: "{}".into(),
        },
    )
    .await
    .unwrap();
    repo::claim_next_queued_task(db.pool()).await.unwrap().unwrap();
    let result = json!({"images":[{"resourceId":"third","outputIndex":7},{"resourceId":"first","outputIndex":0},
        {"resourceId":"second","outputIndex":3}]});
    assert!(
        repo::complete_task_succeeded(db.pool(), &task.id, &result.to_string(), "")
            .await
            .unwrap()
    );
    db.pool().close().await;
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let app = router(&db, &owner);
    let run = format!("/api/canvas-workflow-runs/{}", row.id);
    let waiting = wait(&app, &run, "waiting_selection").await;
    assert_eq!(waiting["steps"][0]["taskId"], task.id);
    assert_eq!(waiting["steps"][1]["candidates"][1]["resourceId"], "second");
    assert_eq!(waiting["steps"][1]["candidates"][1]["outputIndex"], 3);
    assert!(
        repo::find_resource_references(db.pool(), &owner, "third")
            .await
            .unwrap()
            .iter()
            .any(|r| r.entity_type == "canvas_workflow_run")
    );
    // A stale candidate moved out of the workspace cannot be selected.
    repo::delete_resource(db.pool(), &owner, "first").await.unwrap();
    insert_resource(&db, "other", "first").await;
    assert_eq!(
        choose(&app, &run, &json!("first")).await.0,
        StatusCode::BAD_REQUEST
    );
    let chosen = choose(&app, &run, &json!("second")).await;
    assert_eq!(chosen.1["data"]["status"], "succeeded");
    assert_eq!(chosen.1["data"]["outputs"][0]["outputIndex"], 3);
    let third = choose(&app, &run, &json!("third")).await;
    assert_eq!(third.0, StatusCode::CONFLICT);
}
