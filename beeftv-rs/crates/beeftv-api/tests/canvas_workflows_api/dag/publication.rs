use super::*;

async fn start_local(app: &Router, op: Value, kind: &str) -> Value {
    let wf = recipes::create(
        app,
        json!({"nodes":[
            {"id":"source","role":"constant","mediaType":kind,"resourceId":"original"},op],
            "edges":[{"fromNodeId":"source","toNodeId":"local"}],"outputNodeIds":["local"]
        }),
    )
    .await;
    let path = format!("/api/canvas-workflows/{}/runs", wf["id"].as_str().unwrap());
    call(
        app,
        &path,
        json!({"clientOperationId":"publication-run","templateRevision":1,"inputs":{}}),
    )
    .await
}

async fn daily(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT coalesce(sum(bytes),0) FROM user_daily_upload_usages")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

fn resize() -> Value {
    json!({"id":"local","role":"operation","mediaType":"image","operationId":"image.resize",
        "operationVersion":1,"config":{"longEdge":48}})
}

async fn only_original(state: &AppState) {
    let rows = repo::list_resources(state.db.pool(), &state.workspace_id, None, 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "original");
    assert_eq!(daily(&state.db).await, 0);
    state
        .storage
        .open_verified(&rows[0].object_key, rows[0].size)
        .await
        .unwrap();
    let mut dir = tokio::fs::read_dir(state.storage.root().join(&state.workspace_id))
        .await
        .unwrap();
    while let Some(file) = dir.next_entry().await.unwrap() {
        assert_eq!(
            file.path(),
            state.storage.resolve_path(&rows[0].object_key).unwrap()
        );
    }
}

#[tokio::test]
async fn failed_publication_removes_only_new_file_and_rolls_back_usage_and_step() {
    let (app, state, _) = fixture().await;
    let db = &state.db;
    recipes::png(db, &state.workspace_id, "original").await;
    sqlx::query("CREATE TRIGGER fixture_publication_failure AFTER INSERT ON resources WHEN NEW.id LIKE 'wf-%'
        BEGIN SELECT RAISE(ABORT,'simulated failure'); END").execute(db.pool()).await.unwrap();
    let run = start_local(&app, resize(), "image").await;
    let failed = changes_until(&app, run, |v| v["status"] == "failed").await;
    assert_eq!(failed["outputs"], json!([]));
    assert!(failed["steps"][0]["resourceId"].is_null());
    only_original(&state).await;
    sqlx::query("DROP TRIGGER fixture_publication_failure")
        .execute(db.pool())
        .await
        .unwrap();
    let queued = call(
        &app,
        &path(&failed, "retry"),
        json!({"expectedVersion":failed["version"]}),
    )
    .await;
    let done = changes_until(&app, queued, |v| v["status"] == "succeeded").await;
    let row = recipes::resource(db, &state.workspace_id, &done["outputs"][0]).await;
    assert_eq!(row.width, 48);
    assert_eq!(daily(db).await, row.size);
}

#[tokio::test]
async fn cancellation_winning_the_commit_race_rejects_a_stale_renderer() {
    let (app, state, _) = fixture().await;
    let db = &state.db;
    recipes::png(db, &state.workspace_id, "original").await;
    let a = state.worker.local_step_permit().await.unwrap();
    let b = state.worker.local_step_permit().await.unwrap();
    let run = start_local(&app, resize(), "image").await;
    let ready = changes_until(&app, run, |v| v["steps"][0]["status"] == "running").await;
    let mut snapshot = repo::get_workflow_run(
        db.pool(),
        &state.workspace_id,
        ready["id"].as_str().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let cancelled = call(&app, &path(&ready, "cancel"), json!({})).await;
    assert_eq!(cancelled["status"], "cancelled");
    drop((a, b));
    let mut late: Value = serde_json::from_str(&snapshot.state_json).unwrap();
    late["steps"][0]["status"] = json!("succeeded");
    late["steps"][0]["resourceId"] = json!("wf-late");
    let input = repo::CreateResourceInput {
        id: Some("wf-late".into()),
        kind: "image".into(),
        provider: "local".into(),
        object_key: format!("{}/wf-late.png", state.workspace_id),
        public_url: String::new(),
        mime_type: "image/png".into(),
        size: 123,
        width: 48,
        height: 32,
        duration_ms: 0,
        etag: String::new(),
    };
    assert!(
        repo::workflow_runs::publish_local(db.pool(), &mut snapshot, late, input, false)
            .await
            .unwrap()
            .is_none()
    );
    only_original(&state).await;
}

#[tokio::test]
#[ignore = "需要 FFmpeg、FFprobe 和 libx264"]
async fn cancellation_cannot_separate_a_video_frame_from_its_receipt() {
    let (app, state, _) = fixture().await;
    let db = &state.db;
    sample_clip(db, &state.workspace_id, "original", false).await;
    // 让取消恰好落在资源记录写入时，只有尚未写回结果的步骤会被取消。
    sqlx::query("CREATE TRIGGER fixture_stop_on_publication AFTER INSERT ON resources WHEN NEW.id LIKE 'wf-%'
        BEGIN UPDATE canvas_workflow_runs SET status='cancelled',
        state_json=json_set(state_json,'$.steps[0].status','cancelled')
        WHERE user_id=NEW.user_id AND status='running' AND json_extract(state_json,'$.steps[0].status')='running'; END")
        .execute(db.pool()).await.unwrap();
    let run = start_local(
        &app,
        json!({"id":"local","role":"operation","mediaType":"image","operationId":"video.frame",
        "operationVersion":1,"config":{"seconds":0.6}}),
        "video",
    )
    .await;
    let done = wait_for_run(&app, &json!({"data":run})).await;
    let rows = repo::list_resources(db.pool(), &state.workspace_id, Some("image"), 10)
        .await
        .unwrap();
    if done["status"] == "cancelled" {
        assert!(
            rows.is_empty(),
            "cancelled workflow retained {} unlinked resources, charged {} bytes",
            rows.len(),
            daily(db).await
        );
        assert_eq!(daily(db).await, 0);
        return;
    }
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(done["steps"][0]["resourceId"], row.id);
    assert_eq!(done["outputs"][0]["resourceId"], row.id);
    assert_eq!(daily(db).await, row.size);
    assert!(
        repo::find_resource_references(db.pool(), &state.workspace_id, &row.id)
            .await
            .unwrap()
            .iter()
            .any(|reference| reference.entity_type == "canvas_workflow_run"
                && reference.entity_id == done["id"])
    );
    state
        .storage
        .open_verified(&row.object_key, row.size)
        .await
        .unwrap();
}
