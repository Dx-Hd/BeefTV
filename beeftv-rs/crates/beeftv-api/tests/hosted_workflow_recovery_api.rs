//! Recovery after a hosted restart, without a browser or a live model.
#[allow(dead_code)]
mod support;

use axum::http::Method;
use beeftv_core::password::sha256_hex;
use beeftv_db::{Database, DbConfig, repo};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use uuid::Uuid;

async fn open(dir: &Path) -> Database {
    let db = Database::open(&DbConfig::from_data_dir(dir)).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    db
}

async fn accepted(db: &Database, text: &str) -> (String, String) {
    let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let definition = json!({
        "nodes": [{"id":"draft","role":"generation","operationId":"generate.text","mediaType":"text"}],
        "edges": [],"outputNodeIds": ["draft"]
    });
    let run_state = json!({
        "steps": [{"nodeId":"draft","status":"pending"}], "inputs": {}, "outputs": []
    });
    let mut run = repo::create_workflow_run_with_op(
        db.pool(),
        &owner,
        Some(Uuid::new_v4().to_string()),
        "template",
        1,
        "text".into(),
        definition.to_string(),
        run_state.to_string(),
        "running".into(),
    )
    .await
    .unwrap();
    let op = repo::workflow_runs::step_operation(&run.id, "draft");
    let task = repo::CreateTaskInput {
        project_id: String::new(),
        client_operation_id: None,
        task_type: "canvas_text".into(),
        prompt: "test".into(),
        operation: "generate.text".into(),
        provider: "fixture".into(),
        model: "fixture".into(),
        input_json: json!({
            "mode":"text",
            "metadata":{"source":"canvas-workflow","nodeId":"draft","clientOperationId":op}
        })
        .to_string(),
    };
    let task = repo::workflow_runs::admit(db.pool(), &mut run, "draft", "text", Ok(task))
        .await
        .unwrap()
        .task;
    let claimed = repo::claim_next_queued_task(db.pool())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, task.id);
    assert!(
        repo::complete_task_succeeded(db.pool(), &task.id, &json!({"text":text}).to_string(), text)
            .await
            .unwrap()
    );
    (owner, run.id)
}

async fn wait(db: &Database, run: &(String, String), text: &str) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let row = repo::get_workflow_run(db.pool(), &run.0, &run.1)
                .await
                .unwrap()
                .unwrap();
            if row.status != "running" {
                assert_eq!(row.status, "succeeded", "{}", row.state_json);
                let data: Value = serde_json::from_str(&row.state_json).unwrap();
                assert_eq!(data["outputs"][0]["text"], text);
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("startup did not resume the workflow");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn primary_can_finish_original_workflow_without_personal_dirs_or_an_active_browser_session() {
    let dir = std::env::temp_dir().join(format!("hosted-primary-{}", Uuid::new_v4()));
    let db = open(&dir).await;
    let token = Uuid::new_v4().to_string();
    repo::register_team_user_with_session(
        db.pool(),
        "owner".into(),
        "owner".into(),
        "test".into(),
        sha256_hex(&token),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE dxtv_team_user_sessions SET expires_at='2000-01-01T00:00:00Z'")
        .execute(db.pool())
        .await
        .unwrap();
    let run = accepted(&db, "primary").await;
    db.pool().close().await;
    assert!(!dir.join("personal-workspaces").is_dir());
    let db = open(&dir).await;
    let app = support::router_for_db(true, db.clone()).await;
    wait(&db, &run, "primary").await;
    let path = format!("/api/canvas-workflow-runs/{}", run.1);
    let (status, _) = support::request(&app, Method::GET, &path, &token, None).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn disabled_primary_stays_stopped_while_a_different_active_workspace_recovers() {
    let dir = std::env::temp_dir().join(format!("hosted-disabled-{}", Uuid::new_v4()));
    let db = open(&dir).await;
    repo::create_team_user_without_session(
        db.pool(),
        "original".into(),
        "owner".into(),
        "test".into(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE dxtv_team_users SET active=0, created_at='2000-01-01T00:00:00Z'")
        .execute(db.pool())
        .await
        .unwrap();
    let root = accepted(&db, "disabled").await;
    let next = repo::create_team_user_without_session(
        db.pool(),
        "secondary".into(),
        "secondary".into(),
        "test".into(),
    )
    .await
    .unwrap();
    let child_dir = dir.join("personal-workspaces").join(sha256_hex(&next.id));
    let child = open(&child_dir).await;
    let run = accepted(&child, "secondary").await;
    child.pool().close().await;
    let _app = support::router_for_db(true, db.clone()).await;
    let child = open(&child_dir).await;
    wait(&child, &run, "secondary").await;
    let row = repo::get_workflow_run(db.pool(), &root.0, &root.1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "running");
}
