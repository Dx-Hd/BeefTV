use super::*;
use crate::{Database, repo};
const OWNER: &str = "film-editor";

fn video(id: &str) -> CreateResourceInput {
    CreateResourceInput {
        id: Some(id.into()),
        kind: "video".into(),
        provider: "local".into(),
        object_key: format!("film-editor/{id}.mp4"),
        public_url: String::new(),
        mime_type: "video/mp4".into(),
        size: 6000,
        width: 480,
        height: 270,
        duration_ms: 1200,
        etag: "hash".into(),
    }
}

fn request(project: &str, resource: &str) -> repo::CreateTaskInput {
    repo::CreateTaskInput{task_type:"timeline_render".into(),operation:"timeline_render".into(),prompt:"时间线渲染".into(),
        project_id:project.into(),provider:"local".into(),model:"ffmpeg".into(),client_operation_id:None,
        input_json:json!({"projectId":project,"renderSources":[{"resourceId":resource,"kind":"video"},{"resourceId":resource,"kind":"audio"}]}).to_string()}
}

#[tokio::test]
async fn admission_checks_canvas_owner_parent_project_and_all_render_sources() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let project = repo::create_project(
        pool,
        OWNER,
        repo::CreateProjectInput {
            name: "剪辑室".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let canvas = repo::create_canvas_project(
        pool,
        OWNER,
        None,
        "分镜".into(),
        "{}".into(),
        project.id.clone(),
        String::new(),
    )
    .await
    .unwrap();
    repo::create_resource(pool, OWNER, video("v"))
        .await
        .unwrap();
    repo::create_resource(pool, "someone", video("foreign"))
        .await
        .unwrap();
    for (scope, id) in [
        ("missing", "v"),
        (&project.id, "foreign"),
        (&canvas.id, "../v"),
    ] {
        assert!(
            repo::create_task(pool, OWNER, request(scope, id))
                .await
                .is_err()
        );
    }
    let mut wrong = request("", "v");
    wrong.input_json = json!({"renderSources":[{"resourceId":"v","kind":"image"}]}).to_string();
    assert!(repo::create_task(pool, OWNER, wrong).await.is_err());
    assert!(
        repo::create_task(pool, "someone", request(&canvas.id, "foreign"))
            .await
            .is_err()
    );
    let admitted = repo::create_task(pool, OWNER, request(&canvas.id, "v"))
        .await
        .unwrap();
    assert_eq!(admitted.status, "queued");
    sqlx::query("UPDATE projects SET status='archived' WHERE id=?")
        .bind(&project.id)
        .execute(pool)
        .await
        .unwrap();
    for scope in [&canvas.id, &project.id] {
        assert!(
            repo::create_task(pool, OWNER, request(scope, "v"))
                .await
                .is_err()
        );
    }
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(total, 1);
}

#[tokio::test]
async fn interrupted_render_is_safe_to_retry_and_cannot_publish_after_cancel_or_write_failure() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    repo::create_resource(pool, OWNER, video("v"))
        .await
        .unwrap();
    let queued = repo::create_task(pool, OWNER, request("", "v"))
        .await
        .unwrap();
    let prior = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert_eq!(prior.id, queued.id);
    repo::requeue_interrupted_tasks(pool).await.unwrap();
    let live = repo::claim_next_queued_task(pool).await.unwrap().unwrap();
    assert_eq!(prior.id, live.id);
    assert_eq!(live.attempts, 2);
    let data: Value = serde_json::from_str(&live.input_json).unwrap();
    let completion = || Completion {
        sources: data["renderSources"].as_array().unwrap(),
        source_hash: data["renderSourceHash"].as_str().unwrap(),
        subtitle_srt: "",
        previous: None,
        file: Some(RenderFile {
            row: video("rendered"),
            endpoint: String::new(),
            bucket: String::new(),
        }),
    };
    assert!(!finish(pool, &prior, completion()).await.unwrap());
    sqlx::query("CREATE TRIGGER reject_render BEFORE UPDATE OF status ON tasks WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT,'blocked'); END")
        .execute(pool).await.unwrap();
    assert!(finish(pool, &live, completion()).await.is_err());
    assert!(
        repo::get_resource(pool, OWNER, "rendered")
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("DROP TRIGGER reject_render")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE resources SET object_key='changed.mp4' WHERE id='v'")
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        finish(pool, &live, completion()).await,
        Err(DbError::Conflict(_))
    ));
    repo::cancel_task(pool, OWNER, &live.id).await.unwrap();
    assert!(!finish(pool, &live, completion()).await.unwrap());
    assert!(
        repo::get_resource(pool, OWNER, "rendered")
            .await
            .unwrap()
            .is_none()
    );
}
