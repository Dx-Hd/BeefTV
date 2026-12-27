//! Real router and a signed, loopback-only object store. No network credentials.
#[path = "support/fixtures.rs"]
mod samples;
#[allow(dead_code)]
mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::{ffmpeg, r2, storage::LocalResourceStore};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{create_team, register, request, router_for_db};
use tower::ServiceExt;
use uuid::Uuid;

struct Site {
    db: Database,
    app: Router,
    owner: String,
    team: String,
    member: String,
    other: String,
}

async fn site() -> Site {
    let dir = std::env::temp_dir().join(format!("playback-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let app = router_for_db(true, db.clone()).await;
    let owner = register(&app, "author").await;
    let member = create_team(&app, &owner, "studio").await;
    let team = sqlx::query_scalar("SELECT id FROM dxtv_teams")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let other = create_team(&app, &owner, "unrelated").await;
    Site {
        db,
        app,
        owner,
        team,
        member,
        other,
    }
}

async fn read(
    app: &Router,
    path: &str,
    token: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::get(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::COOKIE, "unrelated=sensitive");
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let (parts, body) = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, 1 << 20).await.unwrap().to_vec(),
    )
}

fn video(id: &str, key: String, etag: String, size: usize) -> repo::CreateResourceInput {
    repo::CreateResourceInput {
        id: Some(id.into()),
        provider: "local".into(),
        kind: "video".into(),
        object_key: key,
        public_url: String::new(),
        size: size as i64,
        width: 0,
        height: 0,
        duration_ms: 0,
        mime_type: "video/mp4".into(),
        etag,
    }
}

async fn interrupted(s: &Site) -> String {
    let id = Uuid::new_v4().to_string();
    let store = LocalResourceStore::from_data_dir(s.db.data_dir());
    let raw = samples::mp4();
    let stored = store
        .put_bytes(&s.team, &id, None, Some("video/mp4"), &raw)
        .await
        .unwrap();
    let resource = repo::create_resource(
        s.db.pool(),
        &s.team,
        video(&id, stored.object_key, stored.etag, raw.len()),
    )
    .await
    .unwrap();
    repo::update_playback(s.db.pool(), &resource, "processing", "", "")
        .await
        .unwrap();
    // Persist the interrupted state, and count claims separately from completions.
    sqlx::query("CREATE TABLE test_video_calls(state TEXT NOT NULL)")
        .execute(s.db.pool())
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER test_video_claim AFTER UPDATE OF playback_status ON resources
            BEGIN INSERT INTO test_video_calls(state) VALUES(NEW.playback_status); END",
    )
    .execute(s.db.pool())
    .await
    .unwrap();
    id
}

async fn changes(db: &Database) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM test_video_calls ORDER BY rowid")
        .fetch_all(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn recovery_checks_workspace_before_reclaiming_an_interrupted_task() {
    let s = site().await;
    let id = interrupted(&s).await;
    let route = format!("/api/team/resources/{id}");
    for token in [&s.owner, &s.other] {
        let (status, _, _) = read(&s.app, &route, token, &[]).await;
        assert!(status.is_client_error());
    }
    assert!(changes(&s.db).await.is_empty());
    let resource = repo::get_resource(s.db.pool(), &s.team, &id)
        .await
        .unwrap()
        .unwrap();
    LocalResourceStore::from_data_dir(s.db.data_dir())
        .delete_object(&resource.object_key)
        .await
        .unwrap();
    let (status, data) = request(&s.app, Method::GET, &route, &s.member, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data["data"]["playbackStatus"], "failed");
    assert_eq!(changes(&s.db).await, ["failed"]);
}

#[tokio::test]
#[ignore = "requires FFmpeg and FFprobe with H.264 support"]
async fn reopening_the_workspace_and_polling_claims_only_one_team_transcode() {
    let s = site().await;
    let id = interrupted(&s).await;
    let route = format!("/api/team/resources/{id}");
    let config = DbConfig::from_data_dir(s.db.data_dir());
    drop(s.app);
    s.db.pool().close().await;
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let app = router_for_db(true, db.clone()).await;
    // Occupy the decoder while concurrent GETs race to recover the same row.
    let mut permits = vec![];
    while let Ok(permit) =
        tokio::time::timeout(Duration::from_millis(50), ffmpeg::transcode_permit()).await
    {
        permits.push(permit);
    }
    let polls = (0..5).map(|_| request(&app, Method::GET, &route, &s.member, None));
    for (status, doc) in futures::future::join_all(polls).await {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(doc["data"]["playbackStatus"], "processing");
    }
    assert_eq!(changes(&db).await, ["processing"]);
    let (status, _) = request(
        &app,
        Method::POST,
        &format!("{route}/playback"),
        &s.member,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changes(&db).await, ["processing"]);
    drop(permits);
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let (status, doc) = request(&app, Method::GET, &route, &s.member, None).await;
            assert_eq!(status, StatusCode::OK);
            if doc["data"]["playbackStatus"] != "processing" {
                assert_eq!(doc["data"]["playbackStatus"], "ready");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(changes(&db).await, ["processing", "ready"]);
    let url = format!("{route}/file?variant=playback");
    let hdrs = [("range", "bytes=4-7")];
    assert_eq!(read(&app, &url, &s.other, &hdrs).await.0, 404);
    let (status, headers, raw) = read(&app, &url, &s.member, &hdrs).await;
    assert_eq!(status, 206);
    assert_eq!(raw, b"ftyp");
    assert!(headers["etag"].to_str().unwrap().ends_with(":pb\""));
}

type Calls = Arc<Mutex<Vec<HeaderMap>>>;
const DATA: &[u8] = b"0123456789";
const ETAG: &str = "\"v2\"";

async fn bucket(State(calls): State<Calls>, uri: Uri, headers: HeaderMap) -> Response {
    assert!(uri.query().is_some_and(|q| q.contains("X-Amz-Signature=")));
    assert!(!headers.contains_key("authorization"));
    assert!(!headers.contains_key("cookie"));
    calls.lock().unwrap().push(headers.clone());
    let tag = [(header::ETAG, ETAG)];
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|h| h == ETAG)
    {
        return (StatusCode::NOT_MODIFIED, tag).into_response();
    }
    match headers.get(header::RANGE).and_then(|h| h.to_str().ok()) {
        // Intentionally ignore If-Range like some S3-compatible origins.
        Some("bytes=2-5" | "bytes=1-4") => (
            StatusCode::PARTIAL_CONTENT,
            tag,
            [(header::CONTENT_RANGE, "bytes 2-5/10")],
            &DATA[2..6],
        )
            .into_response(),
        Some("bytes=20-") => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            tag,
            [(header::CONTENT_RANGE, "bytes */10")],
            "private object error",
        )
            .into_response(),
        None => (StatusCode::OK, tag, DATA).into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[tokio::test]
async fn object_proxy_honors_validators_ranges_and_redacts_upstream_errors() {
    let s = site().await;
    let calls = Calls::default();
    let mock = Router::new()
        .route("/fixtures/beeftv/resources/{*key}", get(bucket))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    r2::save_config(
        s.db.data_dir(),
        r2::ReferenceStorageConfig {
            enabled: true,
            endpoint: base.clone(),
            bucket: "fixtures".into(),
            region: "auto".into(),
            access_key_id: "fixture-access".into(),
            secret_access_key: "fixture-secret".into(),
            public_base_url: String::new(),
        },
    )
    .unwrap();
    let workspace = repo::ensure_default_workspace(s.db.pool())
        .await
        .unwrap()
        .id;
    for (id, user, endpoint, token) in [
        ("shared", &s.team, "team/resources", &s.member),
        ("personal", &workspace, "resources", &s.owner),
    ] {
        let key = format!("beeftv/resources/{user}/{id}.mp4");
        let mut input = video(id, key, "\"v1\"".into(), DATA.len());
        input.provider = "s3".into();
        repo::create_stored_resource(s.db.pool(), user, input, &base, "fixtures")
            .await
            .unwrap();
        let path = format!("/api/{endpoint}/{id}/file?variant=playback&proxy=1");
        let hdrs = [("range", "bytes=2-5"), ("if-range", ETAG)];
        calls.lock().unwrap().clear();
        assert!(
            read(&s.app, &path, &s.other, &hdrs)
                .await
                .0
                .is_client_error()
        );
        assert!(calls.lock().unwrap().is_empty());
        let (status, head, raw) = read(&s.app, &path, token, &hdrs).await;
        assert_eq!(status, 206);
        assert_eq!(head["content-range"], "bytes 2-5/10");
        assert_eq!(head["etag"], ETAG);
        assert_eq!(raw, &DATA[2..6]);
        assert_eq!(calls.lock().unwrap()[0]["if-range"], ETAG);

        for range in ["bytes=2-5", "bytes=20-"] {
            let (status, head, raw) = read(
                &s.app,
                &path,
                token,
                &[("range", range), ("if-range", "\"v1\"")],
            )
            .await;
            assert_eq!(status, 200);
            assert_eq!(head["etag"], ETAG);
            assert_eq!(raw, DATA);
            assert!(!head.contains_key(header::CONTENT_RANGE));
            let log = calls.lock().unwrap();
            assert_eq!(log[log.len() - 2]["if-range"], "\"v1\"");
            assert!(!log.last().unwrap().contains_key(header::RANGE));
        }
        let (status, head, raw) = read(&s.app, &path, token, &[("if-none-match", ETAG)]).await;
        assert_eq!(status, 304);
        assert_eq!(head["etag"], ETAG);
        assert!(raw.is_empty());
        assert_eq!(calls.lock().unwrap().last().unwrap()["if-none-match"], ETAG);
        let (status, head, raw) = read(&s.app, &path, token, &[("range", "bytes=20-")]).await;
        assert_eq!(status, 416);
        assert_eq!(head["content-range"], "bytes */10");
        assert!(raw.is_empty());
        let (status, _, raw) = read(&s.app, &path, token, &[("range", "bytes=1-4")]).await;
        assert_eq!(status, 502);
        assert!(!raw.windows(4).any(|part| part == &DATA[2..6]));
    }
    server.abort();
}
