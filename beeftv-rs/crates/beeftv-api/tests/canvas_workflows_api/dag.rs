#[path = "dag/publication.rs"]
mod publication;

use super::*;
use axum::{
    Json,
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

const WATCH: &str = "/api/canvas-workflow-runs/changes";

struct Model {
    ready: Semaphore,
    release: Semaphore,
    calls: Mutex<Vec<String>>,
    downloads: AtomicUsize,
}

fn image() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(vec![]);
    image::DynamicImage::new_rgb8(8, 8)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

async fn fixture() -> (Router, AppState, Arc<Model>) {
    let dir = std::env::temp_dir().join(format!("beeftv-dag-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    beeftv_core::model_config::save(db.data_dir(),json!({
      "imageModel":"fixture::draw",
      "channels":[{"id":"fixture","enabled":true,"baseUrl":format!("{origin}/v1"),
          "models":["draw"],"modelProfiles":[{"model":"draw","capability":"image","protocol":"openai-images"}]}]
    }),1).unwrap();
    let model = Arc::new(Model {
        ready: Semaphore::new(0),
        release: Semaphore::new(0),
        calls: Mutex::default(),
        downloads: AtomicUsize::new(0),
    });
    let (generate, edits, files) = (model.clone(), model.clone(), model.clone());
    let upstream = Router::new()
        .route(
            "/v1/images/generations",
            post(move |Json(input): Json<Value>| async move {
                let prompt = input["prompt"].as_str().unwrap().to_owned();
                generate.calls.lock().unwrap().push(prompt.clone());
                if prompt.starts_with("hold") {
                    generate.ready.add_permits(1);
                    generate.release.acquire().await.unwrap().forget();
                }
                if prompt == "recover" {
                    return Json(json!({"data":[{"url":format!("{origin}/file")}]}));
                }
                Json(json!({"data":[{"b64_json":STANDARD.encode(image())}]}))
            }),
        )
        .route(
            "/v1/images/edits",
            post(move || async move {
                edits.calls.lock().unwrap().push("edit".to_string());
                Json(json!({"data":[{"b64_json":STANDARD.encode(image())}]}))
            }),
        )
        .route(
            "/file",
            get(move || async move {
                let (code, bytes) = if files.downloads.fetch_add(1, Ordering::SeqCst) == 0 {
                    (StatusCode::SERVICE_UNAVAILABLE, vec![])
                } else {
                    (StatusCode::OK, image())
                };
                (code, [("content-type", "image/png")], bytes)
            }),
        );
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (app, state) = router_with_limit(&db, &ws.id, 2);
    (app, state, model)
}

async fn call(app: &Router, path: &str, body: Value) -> Value {
    let (status, res) = send_json(app, Method::POST, path, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{path} {res}");
    assert_eq!(res["code"], 0, "{path} {res}");
    res["data"].clone()
}

async fn start(app: &Router, prompts: &[&str], dependency: bool) -> Value {
    let nodes:Vec<Value>=prompts.iter().enumerate().map(|(i,p)|json!({
        "id":format!("n{i}"),"role":"operation","operationId":"generate.image","operationVersion":1,
        "mediaType":"image","config":{"prompt":p,"modelOption":"fixture::draw","count":1}
    })).collect();
    let last = nodes.last().unwrap()["id"].clone();
    let edges = if dependency {
        json!([{"fromNodeId":"n0","toNodeId":last,"toPort":"referenceImages"}])
    } else {
        json!([])
    };
    let def = json!({"version":1,"nodes":nodes,"edges":edges,"outputNodeIds":nodes.iter().skip(usize::from(dependency)).map(|v|v["id"].clone()).collect::<Vec<_>>()});
    let template = recipes::create(app, def).await;
    let path = format!(
        "/api/canvas-workflows/{}/runs",
        template["id"].as_str().unwrap()
    );
    let input = json!({"clientOperationId":Uuid::new_v4(),"inputs":{},"templateRevision":template["revision"]});
    let (a, b) = tokio::join!(call(app, &path, input.clone()), call(app, &path, input));
    assert_eq!(a["id"], b["id"]);
    a
}
fn path(run: &Value, action: &str) -> String {
    format!(
        "/api/canvas-workflow-runs/{}/{action}",
        run["id"].as_str().unwrap()
    )
}

async fn changes_until(app: &Router, mut run: Value, check: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !check(&run) {
            let prev = run["version"].as_u64().unwrap();
            let updated = call(
                app,
                WATCH,
                json!({"items":[{"id":run["id"],"version":prev}],"waitMs":3000}),
            )
            .await;
            if let Some(next) = updated["runs"].as_array().unwrap().first() {
                assert_eq!(next["id"], run["id"]);
                assert!(next["version"].as_u64().unwrap() > prev);
                assert!(!next.to_string().contains("attemptId"));
                run = next.clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing change: {run}"));
    run
}

#[tokio::test]
async fn parallel_steps_are_capped_and_pause_only_stops_new_work() {
    let (app, state, model) = fixture().await;
    let first = start(&app, &["hold-a", "hold-b", "last"], false).await;
    tokio::time::timeout(Duration::from_secs(10), model.ready.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    let paused = call(&app, &path(&first, "pause"), json!({})).await;
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["steps"][2]["status"], "pending");
    assert_eq!(
        call(&app, &path(&first, "pause"), json!({})).await["version"],
        paused["version"]
    );
    let foreign = build_router(AppState {
        workspace_id: "another-user".into(),
        ..state
    });
    for url in [
        WATCH.to_owned(),
        path(&first, "resume"),
        path(&first, "cancel"),
    ] {
        let (status, _) = send_json(
            &foreign,
            Method::POST,
            &url,
            Some(json!({"items":[{"id":first["id"]}],"waitMs":0})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{url}");
    }
    let delete = format!(
        "/api/canvas-workflows/{}",
        first["templateId"].as_str().unwrap()
    );
    assert_eq!(
        send_json(&app, Method::DELETE, &delete, None).await.0,
        StatusCode::CONFLICT
    );
    model.release.add_permits(2);
    let idle = changes_until(&app, paused, |v| {
        v["steps"][0]["status"] == "succeeded" && v["steps"][1]["status"] == "succeeded"
    })
    .await;
    assert_eq!(idle["status"], "paused");
    let no_changes = call(
        &app,
        WATCH,
        json!({"items":[{"id":idle["id"],"version":idle["version"]}],"waitMs":20}),
    )
    .await;
    assert_eq!(no_changes, json!({"runs":[]}));
    assert_eq!(model.calls.lock().unwrap().len(), 2);
    let resumed = call(&app, &path(&idle, "resume"), json!({})).await;
    let done = changes_until(&app, resumed, |v| v["status"] == "succeeded").await;
    assert_eq!(done["outputs"].as_array().unwrap().len(), 3);
    assert_eq!(done["steps"][0]["taskId"], idle["steps"][0]["taskId"]);
    let calls = model.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2], "last");
}

#[tokio::test]
async fn failed_branch_blocks_only_descendants_and_recovers_only_the_original_result() {
    let (app, _state, model) = fixture().await;
    let run = start(&app, &["recover", "independent", "requires-first"], true).await;
    let failed = changes_until(&app, run, |run| run["status"] == "failed").await;
    assert_eq!(failed["steps"][0]["status"], "failed");
    assert_eq!(failed["steps"][1]["status"], "succeeded");
    assert_eq!(failed["steps"][2]["status"], "blocked");
    assert_eq!(failed["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(model.calls.lock().unwrap().len(), 2);
    let retry = path(&failed, "retry");
    assert_eq!(
        send_json(&app, Method::POST, &retry, Some(json!({})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let command = json!({"expectedVersion":failed["version"]});
    let queued = call(&app, &retry, command.clone()).await;
    let done = changes_until(&app, queued, |run| run["status"] == "succeeded").await;
    assert_eq!(
        send_json(&app, Method::POST, &retry, Some(command)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(done["steps"][0]["taskId"], failed["steps"][0]["taskId"]);
    assert_eq!(done["steps"][1], failed["steps"][1]);
    assert_eq!(done["steps"][2]["status"], "succeeded");
    assert_eq!(model.downloads.load(Ordering::SeqCst), 2);
    let calls = model.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2], "edit");
}

#[tokio::test]
async fn held_steps_survive_restart_and_cancelled_receipts_cannot_be_claimed() {
    let (app, state, model) = fixture().await;
    let a = state.worker.local_step_permit().await.unwrap();
    let b = state.worker.local_step_permit().await.unwrap();
    let initial = start(&app, &["a", "b", "c"], false).await;
    let queued = changes_until(&app, initial, |v| v["steps"][1]["taskId"].is_string()).await;
    let paused = call(&app, &path(&queued, "pause"), json!({})).await;
    let held: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE status='held'")
        .fetch_one(state.db.pool())
        .await
        .unwrap();
    assert_eq!(held, 2);
    let cfg = DbConfig::from_data_dir(state.db.data_dir());
    state.worker.shutdown();
    drop((a, b, app));
    state.db.pool().close().await;
    let db = Database::open(&cfg).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let app = router(&db, &state.workspace_id);
    let id = &queued["id"];
    for bad in [
        json!({"items":[]}),
        json!({"items":[{"id":id},{"id":id}]}),
        json!({"items":[{"id":id}],"waitMs":15001}),
        json!({"items":(0..101).map(|i|json!({"id":i.to_string()})).collect::<Vec<_>>()}),
    ] {
        assert_eq!(
            send_json(&app, Method::POST, WATCH, Some(bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let check = call(&app, WATCH, json!({"items":[{"id":id}],"waitMs":0})).await;
    assert_eq!(check["runs"][0]["status"], "paused");
    assert_eq!(check["runs"][0]["steps"], paused["steps"]);
    let cancelled = call(&app, &path(&queued, "cancel"), json!({})).await;
    assert!(
        cancelled["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "cancelled")
    );
    assert_eq!(
        call(&app, &path(&queued, "cancel"), json!({})).await,
        cancelled
    );
    assert_eq!(
        send_json(
            &app,
            Method::POST,
            &path(&queued, "resume"),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let cancelled: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE status='cancelled'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(cancelled, 2);
    assert!(
        repo::claim_next_queued_task(db.pool())
            .await
            .unwrap()
            .is_none()
    );
    assert!(model.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn waiting_local_render_releases_capacity_on_pause() {
    let (app, state, _) = fixture().await;
    recipes::png(&state.db, &state.workspace_id, "picture").await;
    let a = state.worker.local_step_permit().await.unwrap();
    let b = state.worker.local_step_permit().await.unwrap();
    let wf = recipes::create(
        &app,
        json!({"nodes":[
        {"id":"source","role":"constant","mediaType":"image","resourceId":"picture"},
        {"id":"resize","role":"operation","mediaType":"image","operationId":"image.resize",
         "operationVersion":1,"config":{"longEdge":40}}],
         "edges":[{"fromNodeId":"source","toNodeId":"resize"}],"outputNodeIds":["resize"]}),
    )
    .await;
    let path_start = format!("/api/canvas-workflows/{}/runs", wf["id"].as_str().unwrap());
    let start = call(
        &app,
        &path_start,
        json!({"clientOperationId":"local-job","inputs":{}}),
    )
    .await;
    let waiting = changes_until(&app, start, |s| s["steps"][0]["status"] == "running").await;
    let paused = call(&app, &path(&waiting, "pause"), json!({})).await;
    drop((a, b));
    let both = tokio::time::timeout(Duration::from_secs(5), async {
        let one = state.worker.local_step_permit().await.unwrap();
        let two = state.worker.local_step_permit().await.unwrap();
        (one, two)
    })
    .await
    .unwrap();
    let changed = call(
        &app,
        WATCH,
        json!({"items":[{"id":paused["id"],"version":paused["version"]}],"waitMs":100}),
    )
    .await;
    assert_eq!(changed["runs"], json!([]));
    drop(both);
    let active = call(&app, &path(&paused, "resume"), json!({})).await;
    let done = changes_until(&app, active, |r| r["status"] == "succeeded").await;
    let output = recipes::resource(&state.db, &state.workspace_id, &done["outputs"][0]).await;
    assert_eq!(output.width, 40);
}

#[tokio::test]
#[ignore = "需要 FFmpeg、FFprobe 和 libx264"]
async fn continuation_waits_for_video_and_uses_the_exact_extracted_frame() {
    let (app, state, _) = fixture().await;
    let db = &state.db;
    assert!(
        state
            .plugin_registry
            .load_from_dir("../../../plugin-packages")
            > 0
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let rev = beeftv_core::model_config::load(db.data_dir())
        .unwrap()
        .revision;
    beeftv_core::model_config::save(
        db.data_dir(),
        json!({
            "videoModel":"fixture::motion","channels":[{"id":"fixture","enabled":true,
                "baseUrl":format!("{origin}/v1"),"apiKey":"local-fixture","models":["motion"],
                "modelProfiles":[{"model":"motion","capability":"video","protocol":"newapi"}]}]
        }),
        rev,
    )
    .unwrap();
    sample_clip(db, &state.workspace_id, "original", false).await;
    let clip = tokio::fs::read(db.data_dir().join("original.mp4"))
        .await
        .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let upstream = Router::new()
        .route(
            "/v1/videos",
            post(move |body: axum::body::Bytes| async move {
                seen.lock().unwrap().push(body);
                Json(json!({"status":"completed","url":format!("{origin}/delivery")}))
            }),
        )
        .route(
            "/delivery",
            get(move || async move { ([("content-type", "video/mp4")], clip) }),
        );
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let video = |id: &str| {
        json!({"id":id,"role":"operation","mediaType":"video",
        "operationId":"generate.video","operationVersion":1,"config":{"modelOption":"fixture::motion","prompt":id}})
    };
    let graph = json!({"version":1,"nodes":[video("next"),video("first"),
        {"id":"last","role":"operation","mediaType":"image","operationId":"video.frame",
         "operationVersion":1,"config":{"seconds":0.96}}],
        "edges":[{"fromNodeId":"first","toNodeId":"last"},
                 {"fromNodeId":"last","toNodeId":"next","toPort":"referenceImages"}],
        "outputNodeIds":["last","next"]});
    let wf = recipes::create(&app, graph).await;
    let run = recipes::run(&app, &wf).await;
    let frame = recipes::resource(db, &state.workspace_id, &run["outputs"][0]).await;
    let frame = tokio::fs::read(state.storage.resolve_path(&frame.object_key).unwrap())
        .await
        .unwrap();
    assert!(frame.starts_with(b"\x89PNG"));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(!requests[0].windows(frame.len()).any(|data| data == frame));
    assert!(requests[1].windows(frame.len()).any(|data| data == frame));
}

#[tokio::test]
async fn workflow_receipts_reject_other_same_owner_tasks_without_cancelling_them() {
    use repo::workflow_runs;
    let dir = std::env::temp_dir().join(format!("beeftv-dag-origin-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let user = repo::ensure_default_workspace(pool).await.unwrap().id;
    let graph = json!({"nodes":[{"id":"node","mediaType":"image","role":"operation",
        "operationId":"generate.image","operationVersion":1}],"edges":[],"outputNodeIds":["node"]});
    let wf = repo::create_workflow_with_definition(
        pool,
        &user,
        "来源测试".into(),
        "".into(),
        graph.to_string(),
    )
    .await
    .unwrap();
    for case in [
        "external",
        "historic-external",
        "held",
        "source",
        "node",
        "operation",
        "historic-original",
    ] {
        let mut run = repo::create_workflow_run_with_op(
            pool,
            &user,
            Some(case.to_owned()),
            &wf.id,
            1,
            wf.name.clone(),
            graph.to_string(),
            json!({"steps":[{"nodeId":"node","status":"running"}],
            "inputs":{},"outputs":[]})
            .to_string(),
            "running".into(),
        )
        .await
        .unwrap();
        let op = if case.starts_with("historic") {
            format!("wf:{}:node:{}", run.id, Uuid::new_v4().simple())
        } else {
            workflow_runs::step_operation(&run.id, "node")
        };
        let input = match case {
            "source" => json!({"metadata":{"source":"ordinary"}}),
            "node" => json!({"metadata":{"nodeId":"another"}}),
            "operation" => json!({"metadata":{"clientOperationId":"other"}}),
            "historic-original" => json!({}),
            _ => {
                json!({"mode":"image","metadata":{"source":"canvas-workflow","nodeId":"node","clientOperationId":op}})
            }
        };
        let fingerprint = if case.ends_with("external") {
            "other-task-fingerprint"
        } else {
            ""
        };
        let task = repo::admit_task(
            pool,
            &user,
            repo::CreateTaskInput {
                project_id: String::new(),
                client_operation_id: Some(op),
                task_type: "canvas_image".into(),
                prompt: "原请求".into(),
                operation: "generate.image".into(),
                provider: "fixture".into(),
                model: "draw".into(),
                input_json: input.to_string(),
            },
            fingerprint,
            vec![],
            None,
        )
        .await
        .unwrap();
        if case == "held" {
            sqlx::query("INSERT INTO rs_legacy_holds(kind,owner_id,identity,original_state) VALUES('task',?,?,'running')")
                .bind(&user).bind(&task.id).execute(pool).await.unwrap();
        }
        let restore =
            workflow_runs::admit(pool, &mut run, "node", "image", Err("无新提交".into())).await;
        if case == "historic-original" {
            assert_eq!(restore.unwrap().task.id, task.id);
            continue;
        }
        assert!(
            matches!(restore, Err(beeftv_db::DbError::Conflict(_))),
            "{case}"
        );
        assert!(
            matches!(
                workflow_runs::cancel(pool, &mut run).await,
                Err(beeftv_db::DbError::Conflict(_))
            ),
            "{case}"
        );
        assert_eq!(
            repo::get_task(pool, &user, &task.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "queued"
        );
    }
}
