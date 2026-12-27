//! Authorization and derived media tests run through the real Axum router.
#[path = "support/fixtures.rs"]
mod samples;
#[allow(dead_code)]
mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
};
use serde_json::{Value, json};
use support::{account_app, create_team, register, request};
use tower::ServiceExt;
use uuid::Uuid;

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::builder().uri(path).method(method);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let (parts, body) = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap()
        .into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, 2 << 20).await.unwrap().to_vec(),
    )
}

async fn upload(app: &Router, team: bool, token: &str, video: bool, raw: &[u8]) -> String {
    let route = if team {
        "/api/team/resources"
    } else {
        "/api/resources"
    };
    let (mime, ext) = if video {
        ("video/mp4", "mp4")
    } else {
        ("image/png", "png")
    };
    let kind = if video { "video" } else { "image" };
    let mut data=format!("--chunk\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n--chunk\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.{ext}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
    data.extend_from_slice(raw);
    data.extend_from_slice(b"\r\n--chunk--\r\n");
    let (status, _, result) = call(
        app,
        Method::POST,
        route,
        &[
            ("x-idempotency-key", &Uuid::new_v4().to_string()),
            ("authorization", &format!("Bearer {token}")),
            ("content-type", "multipart/form-data; boundary=chunk"),
        ],
        data,
    )
    .await;
    let doc: Value = serde_json::from_slice(&result).unwrap();
    assert_eq!(status, 200, "{doc}");
    let data = if team {
        &doc["data"]
    } else {
        &doc["data"]["resource"]
    };
    data["id"].as_str().unwrap().to_owned()
}

fn png(n: u8) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(900, 600, image::Rgb([n, 12, 80]));
    let mut raw = std::io::Cursor::new(vec![]);
    img.write_to(&mut raw, image::ImageFormat::Png).unwrap();
    raw.into_inner()
}

#[tokio::test]
async fn original_preview_and_transcode_check_the_same_workspace_and_historical_paths() {
    use beeftv_db::{Database, DbConfig, repo};
    let dir = std::env::temp_dir().join(format!("media-paths-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let app = support::router_for_db(true, db.clone()).await;
    let token = register(&app, "reader").await;
    create_team(&app, &token, "shared").await;
    let team: String = sqlx::query_scalar("SELECT id FROM dxtv_teams")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let auth = format!("Bearer {token}");
    let root = dir.join("resources");
    let register_file = async |user: &str, id: &str, key: &str, mime: &str, size: usize| {
        repo::create_resource(
            db.pool(),
            user,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: mime.split('/').next().unwrap().into(),
                provider: "local".into(),
                object_key: key.to_owned(),
                public_url: String::new(),
                mime_type: mime.into(),
                size: size as i64,
                width: 0,
                height: 0,
                duration_ms: 0,
                etag: String::new(),
            },
        )
        .await
        .unwrap();
    };
    let raw = png(89);
    for (i, key) in [
        format!("{owner}/new.png"),
        format!("users/{owner}/image/2024/02/03/go.png"),
        format!("users/{owner}/canvas-import/go.png"),
        "historical.png".to_owned(),
        "old-library/icon.png".to_owned(),
    ]
    .iter()
    .enumerate()
    {
        let id = format!("picture-{i}");
        let path = root.join(key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &raw).unwrap();
        register_file(&owner, &id, key, "image/png", raw.len()).await;
        let path = format!("/api/resources/{id}");
        let (status, _, bytes) = call(
            &app,
            Method::GET,
            &format!("{path}/file"),
            &[("authorization", &auth), ("range", "bytes=0-3")],
            vec![],
        )
        .await;
        assert_eq!(status, 206, "{key}");
        assert_eq!(bytes, &raw[..4]);
        let (status, _, bytes) = call(
            &app,
            Method::GET,
            &format!("{path}/thumbnail"),
            &[("authorization", &auth)],
            vec![],
        )
        .await;
        assert_eq!(status, 200, "{key}");
        assert!(bytes.starts_with(&[0xff, 0xd8]));
    }
    let video = samples::mp4();
    let mut rejected = vec![
        format!("{team}/clip.mp4"),
        "users/not-the-owner/video/clip.mp4".to_owned(),
        "shared-old-file.mp4".to_owned(),
    ];
    register_file(&team, "foreign", &rejected[2], "video/mp4", video.len()).await;
    for key in &rejected {
        let path = root.join(key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &video).unwrap();
    }
    let linked = format!("{owner}/link.mp4");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join(&rejected[0]), root.join(&linked)).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(root.join(&rejected[0]), root.join(&linked))
    {
        assert_eq!(e.raw_os_error(), Some(1314), "unexpected symlink error {e}");
    }
    if root.join(&linked).exists() {
        rejected.push(linked);
    }
    for (i, key) in rejected.iter().enumerate() {
        let id = format!("broken-{i}");
        register_file(&owner, &id, key, "video/mp4", video.len()).await;
        for (method, suffix) in [
            (Method::GET, "file"),
            (Method::GET, "file?variant=playback"),
            (Method::GET, "thumbnail"),
            (Method::POST, "playback"),
        ] {
            let (status, _, bytes) = call(
                &app,
                method,
                &format!("/api/resources/{id}/{suffix}"),
                &[("authorization", &auth)],
                vec![],
            )
            .await;
            assert_eq!(status, 404, "{key} {suffix}");
            assert_ne!(bytes, video);
        }
    }
}

#[tokio::test]
async fn team_grant_is_http_only_path_bound_and_checks_the_member_session_again() {
    let (app, owner) = account_app().await;
    let member = create_team(&app, &owner, "clips").await;
    let second = create_team(&app, &owner, "other").await;
    let video = samples::mp4();
    let id = upload(&app, true, &member, true, &video).await;
    let other = upload(&app, true, &member, true, &video).await;
    let base = format!("/api/team/resources/{id}");
    let file = format!("{base}/file");
    let grant = format!("{base}/playback-access");
    assert_eq!(
        request(&app, Method::POST, &grant, &second, None).await.0,
        404
    );
    let auth = format!("Bearer {member}");
    let (status, h, b) = call(
        &app,
        Method::POST,
        &grant,
        &[("authorization", &auth), ("x-forwarded-proto", "https")],
        vec![],
    )
    .await;
    assert_eq!(status, 200);
    let cookie = h["set-cookie"].to_str().unwrap();
    let (pair, attributes) = cookie.split_once(';').unwrap();
    for attr in [
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=600",
        "Secure",
        &format!("Path={file}"),
    ] {
        assert!(attributes.split(';').any(|s| s.trim() == attr));
    }
    assert!(!cookie.contains(&member));
    let doc: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(doc["data"], json!({"expiresIn":600}));
    let read = [("cookie", pair), ("range", "bytes=4-7")];
    let url = format!("{file}?variant=playback");
    let (code, h, b) = call(&app, Method::GET, &url, &read, vec![]).await;
    assert_eq!(code, 206);
    assert_eq!(h["accept-ranges"], "bytes");
    assert_eq!(b, b"ftyp");
    let (code, _, b) = call(&app, Method::HEAD, &file, &read, vec![]).await;
    assert_eq!(code, 206);
    assert!(b.is_empty());
    for path in [
        format!("/api/team/resources/{other}/file"),
        format!("{base}/thumbnail"),
        base.clone(),
        format!("/api/resources/{id}/file"),
        "/api/team/resources".to_owned(),
    ] {
        let (status, _, _) = call(&app, Method::GET, &path, &read, vec![]).await;
        assert!(status.is_client_error(), "{path} {status}");
    }
    for value in ["Bearer invalid", "Basic unknown", "Bearer "] {
        let (status, _, _) = call(
            &app,
            Method::GET,
            &file,
            &[("cookie", pair), ("authorization", value)],
            vec![],
        )
        .await;
        assert!(status.is_client_error());
    }
    assert!(
        call(&app, Method::POST, &grant, &read, vec![])
            .await
            .0
            .is_client_error()
    );
    assert_eq!(
        request(&app, Method::POST, "/api/team/logout", &member, None)
            .await
            .0,
        200
    );
    assert_eq!(call(&app, Method::GET, &file, &read, vec![]).await.0, 401);
}

#[tokio::test]
async fn private_thumbnails_revalidate_without_granting_original_bytes() {
    let (app, owner) = account_app().await;
    let guest = register(&app, "different").await;
    let team = create_team(&app, &owner, "preview").await;
    let raw = png(120);
    for (shared, token, root) in [
        (false, &owner, "/api/resources"),
        (true, &team, "/api/team/resources"),
    ] {
        let id = upload(&app, shared, token, false, &raw).await;
        let auth = format!("Bearer {token}");
        let path = format!("{root}/{id}/thumbnail?v=client-tag");
        let (status, headers, body) = call(
            &app,
            Method::GET,
            &path,
            &[("authorization", &auth)],
            vec![],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "image/jpeg");
        assert_eq!(headers["cache-control"], "private, no-store");
        let image = image::load_from_memory(&body).unwrap();
        assert_eq!(image.width(), 512);
        assert!(image.height() <= 512);
        let etag = headers["etag"].to_str().unwrap();
        let (status, _, body) = call(
            &app,
            Method::GET,
            &path,
            &[("authorization", &auth), ("if-none-match", etag)],
            vec![],
        )
        .await;
        assert_eq!(status, 304);
        assert!(body.is_empty());
        let wrong = format!("Bearer {guest}");
        let (status, _, _) = call(
            &app,
            Method::GET,
            &path,
            &[("authorization", &wrong), ("if-none-match", etag)],
            vec![],
        )
        .await;
        assert!(status.is_client_error());
        if !shared {
            assert_eq!(
                request(&app, Method::DELETE, &format!("{root}/{id}"), token, None)
                    .await
                    .0,
                200
            );
            assert_eq!(
                call(
                    &app,
                    Method::GET,
                    &path,
                    &[("authorization", &auth)],
                    vec![]
                )
                .await
                .0,
                404
            );
        }
    }
}

#[tokio::test]
async fn preview_failure_is_not_an_upload_error_or_a_silent_full_download() {
    let (app, owner) = account_app().await;
    let invalid = b"broken image";
    let id = upload(&app, false, &owner, false, invalid).await;
    let auth = format!("Bearer {owner}");
    let root = format!("/api/resources/{id}");
    let (status, _, bytes) = call(
        &app,
        Method::GET,
        &format!("{root}/thumbnail"),
        &[("authorization", &auth)],
        vec![],
    )
    .await;
    assert_eq!(status, 503);
    assert_ne!(bytes, invalid);
    let (status, _, bytes) = call(
        &app,
        Method::GET,
        &format!("{root}/file"),
        &[("authorization", &auth)],
        vec![],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(bytes, invalid);
}
