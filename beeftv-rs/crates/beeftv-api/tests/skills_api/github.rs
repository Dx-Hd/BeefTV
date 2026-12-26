use super::*;

#[tokio::test]
async fn github_install_sync_failure_and_rollback_only_use_mock() {
    const FLAG: &str = "CANVAS_GITHUB_SKILL_TEST_SERVER";
    const CHILD: &str = "BEEFTV_TEST_SKILLS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        use axum::{extract::Request as HttpRequest, response::IntoResponse};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let index = Arc::new(AtomicUsize::new(0));
        let hits = index.clone();
        let handler = move |request: HttpRequest| {
            let index = index.clone();
            async move {
                let first = "a".repeat(40);
                let next = "b".repeat(40);
                let path = request.uri().path();
                if path == "/repos/demo/tools" {
                    return axum::Json(json!({"default_branch":"main"})).into_response();
                }
                if path == "/repos/demo/tools/commits/main" {
                    let meta = match index.fetch_add(1, Ordering::SeqCst) {
                        0 | 1 => {
                            json!({"sha":first,"commit":{"tree":{"sha":"898311cc66722d6f5a3b6453918d366e2a6aa1ad"}}})
                        }
                        2 => json!({"sha":"c".repeat(40),"commit":{"tree":{"sha":"d".repeat(40)}}}),
                        3 => {
                            return (StatusCode::SERVICE_UNAVAILABLE, "github_pat_secret")
                                .into_response();
                        }
                        _ => json!({"sha":next}),
                    };
                    return axum::Json(meta).into_response();
                }
                if let Some(commit) = path.strip_prefix("/demo/tools/zip/") {
                    let data = if commit == first {
                        "# Demo v1\n\nfirst"
                    } else {
                        "# Demo v2\n\nsecond"
                    };
                    return zip(
                        &[(&format!("tools-{commit}/sample/SKILL.md"), data.as_bytes())],
                        commit,
                    )
                    .into_response();
                }
                StatusCode::NOT_FOUND.into_response()
            }
        };
        let api = Router::new().fallback(handler);
        let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        // 隔离进程环境，避免并发测试共享或修改网络配置。
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "github::github_install_sync_failure_and_rollback_only_use_mock",
                "--nocapture",
            ])
            .env(FLAG, &server)
            .env(CHILD, &server)
            .output()
            .await
            .unwrap();
        task.abort();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            6,
            "必须实际接收同一测试进程的安装与 5 次同步请求"
        );
        return;
    }
    let mock = std::env::var(FLAG).unwrap();
    assert_eq!(std::env::var(CHILD).unwrap(), mock);
    assert!(mock.starts_with("http://127.0.0.1:"));
    let dir = Temp::new();
    let db = dir.open().await;
    let app = build_router(state(&db, OWNER));
    let first = call(
        &app,
        "POST",
        "/install/github",
        json!({"url":"https://github.com/demo/tools.git","subdir":"sample","autoUpdate":true}),
        true,
    )
    .await["skill"]
        .clone();
    assert_eq!(first["sourceUrl"], "https://github.com/demo/tools");
    assert_eq!(first["sourceRef"], "main");
    assert_eq!(first["sourceCommit"], "a".repeat(40));
    assert_eq!(first["skillName"], "Demo v1");
    let key = path(&first);
    let sync = format!("{key}/sync");
    let other = build_router(state(&db, "other"));
    call(&other, "POST", &sync, Value::Null, false).await;
    assert_eq!(
        set(&app, "POST", &sync).await["versionId"],
        first["versionId"]
    );
    let versions = format!("/market/versions{key}");
    assert_eq!(
        get(&app, &versions).await["versions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for _ in 0..2 {
        let failure = call(&app, "POST", &sync, Value::Null, false).await;
        let after = get(&app, &key).await;
        assert_eq!(after["skill"]["syncStatus"], "failed");
        assert_eq!(after["skill"]["versionId"], first["versionId"]);
        assert_eq!(after["skill"]["lastSyncedAt"], first["lastSyncedAt"]);
        assert!(!format!("{failure}{after}").contains("github_pat_secret"));
    }
    set(&app, "DELETE", &format!("{key}/add")).await;
    let stale = repo_skills::sync_target(&db, OWNER, first["skillId"].as_str().unwrap())
        .await
        .unwrap();
    let changed = set(&app, "POST", &sync).await;
    assert_eq!(changed["syncStatus"], "synced");
    assert_eq!(changed["skillName"], "Demo v2");
    assert_eq!(changed["isAdded"], false);
    assert_ne!(changed["versionId"], first["versionId"]);
    assert!(
        repo_skills::sync_result(
            &db,
            &stale,
            Err(beeftv_db::repo_skill_context::Error::bad(
                "unavailable",
                "模拟过期结果"
            ))
        )
        .await
        .is_err()
    );
    assert_eq!(
        repo_skills::auto_updates(&db, OWNER).await.unwrap(),
        [first["skillId"].as_str().unwrap()]
    );
    assert!(
        repo_skills::auto_updates(&db, "other")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        get(&app, &versions).await["versions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let damaged = Pin::parse(&changed).unwrap();
    fs::remove_file(
        package::archive_path(&dir.0, &damaged.skill_id, &damaged.version_id, false).unwrap(),
    )
    .unwrap();
    call(&app, "GET", &format!("{key}/files"), Value::Null, false).await;
    let repaired = set(&app, "POST", &sync).await;
    assert_eq!(repaired["isAdded"], false);
    assert_ne!(repaired["versionId"], damaged.version_id);
    assert_eq!(repaired["contentHash"], damaged.content_hash);
    assert_eq!(
        get(&app, &format!("{key}/bundle")).await["bundle"]["versionId"],
        repaired["versionId"]
    );
    let restored = call(
        &app,
        "POST",
        "/market/rollback",
        json!({
            "skillId":first["skillId"],"versionId":first["versionId"]
        }),
        true,
    )
    .await;
    assert_eq!(restored["skill"]["sourceCommit"], first["sourceCommit"]);
    assert_eq!(restored["skill"]["instruction"], first["instruction"]);
    assert_eq!(restored["skill"]["isAdded"], true);
    db.pool().close().await;
}
