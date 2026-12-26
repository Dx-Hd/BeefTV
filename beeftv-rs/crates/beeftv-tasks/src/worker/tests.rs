use super::*;
use beeftv_db::repo::{CreateTaskBindingInput, CreateTaskInput};
use uuid::Uuid;

#[tokio::test]
async fn worker_executes_mock_task_and_emits_persisted_sse_events() {
    let dir = std::env::temp_dir().join(format!("beeftv-worker-text-{}", Uuid::new_v4()));
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

    let hub = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&dir);
    let handle = spawn_task_worker(
        db.clone(),
        hub.clone(),
        storage,
        PluginRegistry::with_builtins(),
        2,
    );

    let task = repo::create_task(
        db.pool(),
        &ws.id,
        CreateTaskInput {
            project_id: "proj-1".to_string(),
            client_operation_id: Some("op-worker-1".to_string()),
            task_type: "text".to_string(),
            prompt: "写一段雨夜天台对峙台词".to_string(),
            operation: "script_generate".to_string(),
            provider: "mock".to_string(),
            model: "mock-v1".to_string(),
            input_json: "{}".to_string(),
        },
    )
    .await
    .unwrap();

    handle.notify();

    let mut finished = None;
    for _ in 0..40 {
        let latest = repo::get_task(db.pool(), &ws.id, &task.id)
            .await
            .unwrap()
            .unwrap();
        if latest.status == "succeeded" {
            finished = Some(latest);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let finished = finished.expect("mock task should complete quickly");
    assert_eq!(finished.progress, 100);
    assert!(finished.text_draft.contains("雨夜天台对峙"));
    assert_eq!(finished.outcome.unwrap().phase, "ready");

    // 验证已同步持久化到 task_text_delta
    let deltas = repo::list_task_text_deltas_after(db.pool(), &ws.id, &task.id, 0)
        .await
        .unwrap();
    assert!(deltas.len() >= 3);

    let (events, rx) = hub.subscribe(&task.id, 0).await;
    assert!(events.len() >= 4);
    assert_eq!(events.last().unwrap().event, "done");
    assert!(rx.is_none());

    handle.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worker_delivers_mock_image_and_video_to_local_storage() {
    let dir = std::env::temp_dir().join(format!("beeftv-worker-img-{}", Uuid::new_v4()));
    let db = Database::open(&beeftv_db::DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

    let canvas = repo::create_canvas_project(
        db.pool(),
        &ws.id,
        None,
        "分镜画布".to_string(),
        r#"{"nodes":[{"id":"shot-node-1","type":"image","data":{}}]}"#.to_string(),
        String::new(),
        String::new(),
    )
    .await
    .unwrap();

    let hub = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&dir);
    let handle = spawn_task_worker(
        db.clone(),
        hub,
        storage.clone(),
        PluginRegistry::with_builtins(),
        2,
    );

    let task = repo::create_task(
        db.pool(),
        &ws.id,
        CreateTaskInput {
            project_id: canvas.id.clone(),
            client_operation_id: Some("op-img-1".to_string()),
            task_type: "image".to_string(),
            prompt: "霓虹雨夜特写".to_string(),
            operation: "image_generate".to_string(),
            provider: "mock".to_string(),
            model: "mock-image".to_string(),
            input_json: "{}".to_string(),
        },
    )
    .await
    .unwrap();

    let binding = repo::create_task_binding(
        db.pool(),
        &ws.id,
        CreateTaskBindingInput {
            task_id: task.id.clone(),
            canvas_project_id: canvas.id.clone(),
            node_id: "shot-node-1".to_string(),
            target_type: "canvas_node".to_string(),
            target_field: "result".to_string(),
        },
    )
    .await
    .unwrap();

    let vid_task = repo::create_task(
        db.pool(),
        &ws.id,
        CreateTaskInput {
            project_id: canvas.id.clone(),
            client_operation_id: Some("op-vid-1".to_string()),
            task_type: "video".to_string(),
            prompt: "镜头推进".to_string(),
            operation: "video_generate".to_string(),
            provider: "mock".to_string(),
            model: "mock-video".to_string(),
            input_json: "{}".to_string(),
        },
    )
    .await
    .unwrap();

    handle.notify();

    let mut delivered = false;
    let mut vid_done = false;
    for _ in 0..60 {
        let bindings = repo::list_task_bindings_by_task(db.pool(), &ws.id, &task.id)
            .await
            .unwrap();
        if bindings
            .iter()
            .any(|b| b.id == binding.id && b.status == "delivered")
        {
            delivered = true;
        }
        if let Some(vt) = repo::get_task(db.pool(), &ws.id, &vid_task.id)
            .await
            .unwrap()
            && vt.status == "succeeded"
        {
            vid_done = true;
        }
        if delivered && vid_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        delivered,
        "image task result should be delivered to binding: {:?}",
        repo::get_task(db.pool(), &ws.id, &task.id)
            .await
            .unwrap()
            .map(|t| (t.status, t.error_code))
    );
    assert!(
        vid_done,
        "mock video task should complete with local resource"
    );

    let resources = repo::list_resources(db.pool(), &ws.id, Some("video"), 10)
        .await
        .unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].provider, "local");
    assert!(!resources[0].object_key.is_empty());
    assert!(storage.read_bytes(&resources[0].object_key).await.is_ok());

    handle.shutdown();
    db.pool().close().await;
    let _ = std::fs::remove_dir_all(&dir);
}
