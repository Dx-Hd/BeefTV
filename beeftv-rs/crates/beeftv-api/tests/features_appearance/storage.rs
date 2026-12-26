use super::*;

#[tokio::test]
async fn local_bootstrap_and_video_slot_match_the_stored_contract() {
    let temp = Temp::new();
    let db = temp.open().await;
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let app = build_router(state(&db, &workspace));
    let features = get(&app, "/api/features", "").await;
    assert_eq!(features["features"]["systemPluginsVisibleToUsers"], true);
    assert_eq!(
        features["features"]["timelineTranscriptionEnabled"],
        beeftv_tasks::worker::transcription::local_config().is_ok()
    );
    let boot = get(&app, "/api/workspace/bootstrap", "").await;
    assert_eq!(boot["features"], features["features"]);
    assert_eq!(boot["storageMode"], "local");
    // ISO BMFF 头足以核验媒体槽位类型和 Range，无需启动播放器。
    let mp4 = b"\x00\x00\x00\x14ftypisom\x00\x00\x02\x00mp41";
    let id = media(&db, &workspace, "video/mp4", mp4).await;
    let (status, reply) = request(
        &app,
        Method::PUT,
        ADMIN,
        "",
        Some(json!({"authVideoResourceId":id,"authVideoAutoplay":false,"skinId":"brand-violet"})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let stored = get(&app, ADMIN, "").await;
    assert_eq!(stored["authVideoResourceId"], id);
    let data = get(&app, PUBLIC, "").await;
    let doc = &data["appearance"];
    assert_eq!(doc["activeSkin"]["id"], "brand-violet");
    assert_eq!(doc["authVideoAutoplay"], false);
    assert_eq!(doc["authVideoConfigured"], true);
    assert_eq!(doc["authVideoPosterUrl"], "");
    assert!(!doc.to_string().contains(&id));
    let (status, headers, body) = raw(
        &app,
        Method::GET,
        doc["authVideoUrl"].as_str().unwrap(),
        "bytes=4-7",
    )
    .await;
    assert_eq!(status, 206);
    assert_eq!(headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(body, b"ftyp");
    db.pool().close().await;
}

#[tokio::test]
async fn object_storage_is_proxied_without_exposing_signed_urls_or_upstream_errors() {
    use axum::response::IntoResponse;
    use beeftv_media::r2::{ReferenceStorageConfig, save_config};
    let temp = Temp::new();
    let db = temp.open().await;
    let (app, owner, admin, _) = app(&db).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let upstream = Router::new().fallback(|req: Request<Body>| async move {
        if !req
            .uri()
            .query()
            .is_some_and(|q| q.contains("X-Amz-Signature="))
            || req.headers().contains_key(header::COOKIE)
            || req.headers().contains_key(header::AUTHORIZATION)
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if req.headers().contains_key(header::RANGE) {
            return (
                [(header::CONTENT_TYPE, "text/plain")],
                "private-upstream-diagnostic",
            )
                .into_response();
        }
        (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::SET_COOKIE, "private-upstream-cookie"),
            ],
            png(),
        )
            .into_response()
    });
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    save_config(
        db.data_dir(),
        ReferenceStorageConfig {
            enabled: true,
            endpoint: endpoint.clone(),
            bucket: "mock-bucket".into(),
            access_key_id: "fixture-brand-only".into(),
            secret_access_key: "fixture-secret".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let key = format!("beeftv/resources/{owner}/poster.png");
    let item = repo::create_stored_resource(
        db.pool(),
        &owner,
        repo::CreateResourceInput {
            id: None,
            kind: "image".into(),
            provider: "s3".into(),
            object_key: key,
            public_url: String::new(),
            mime_type: "image/png".into(),
            size: png().len() as i64,
            width: 1,
            height: 1,
            duration_ms: 0,
            etag: String::new(),
        },
        &endpoint,
        "mock-bucket",
    )
    .await
    .unwrap();
    let (status, reply) = request(
        &app,
        Method::PUT,
        ADMIN,
        &admin,
        Some(json!({"authVideoPosterResourceId":item.id})),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let public = get(&app, PUBLIC, "").await;
    let slot = public["appearance"]["authVideoPosterUrl"].as_str().unwrap();
    assert!(slot.starts_with("/api/public/appearance/assets/poster?v="));
    let req = Request::get(slot)
        .header(header::COOKIE, "local-cookie=viewer")
        .header(header::AUTHORIZATION, "Bearer local-only")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "public, no-cache"
    );
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    let hdrs = format!("{:?}", response.headers());
    assert_eq!(
        to_bytes(response.into_body(), 1 << 10).await.unwrap(),
        png()
    );
    let (status, error_headers, body) = raw(&app, Method::GET, slot, "bytes=1-4").await;
    assert_eq!(status, 502);
    let exposed = format!(
        "{public} {hdrs} {error_headers:?} {}",
        String::from_utf8_lossy(&body)
    );
    for text in [
        &endpoint,
        "fixture-brand-only",
        "fixture-secret",
        "private-upstream",
        "X-Amz",
        "mock-bucket",
        &item.id,
    ] {
        assert!(!exposed.contains(text));
    }
    server.abort();
    db.pool().close().await;
}

#[tokio::test]
async fn saving_multiple_slots_and_deleting_the_same_upload_are_serialized() {
    let temp = Temp::new();
    let db = temp.open().await;
    let workspace = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let app = build_router(state(&db, &workspace));
    let mut bytes = b"--BRAND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"logo.png\"\r\nContent-Type: image/png\r\n\r\n".to_vec();
    bytes.extend(png());
    bytes.extend_from_slice(b"\r\n--BRAND\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nimage\r\n--BRAND--\r\n");
    let req = Request::post("/api/resources")
        .header("x-idempotency-key", "brand-asset-1")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=BRAND")
        .body(Body::from(bytes))
        .unwrap();
    let saved = app.clone().oneshot(req).await.unwrap();
    assert_eq!(saved.status(), 200);
    let result: Value =
        serde_json::from_slice(&to_bytes(saved.into_body(), 64 << 10).await.unwrap()).unwrap();
    let first = result["data"]["resource"]["id"].as_str().unwrap();
    assert!(
        repo::resource_upload_key(db.pool(), &workspace, first)
            .await
            .unwrap()
            .is_some()
    );
    let second = media(&db, &workspace, "image/png", &png()).await;
    let payload = |a: &str, b: &str| {
        Some(json!({"logoResourceId":a,"darkLogoResourceId":a,"authVideoPosterResourceId":b}))
    };
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            request(&app, Method::PUT, ADMIN, "", payload(first, &second)),
            request(&app, Method::PUT, ADMIN, "", payload(&second, first)),
        )
    })
    .await
    .expect("重复槽位和反向顺序不能死锁");
    assert_eq!((a.0.as_u16(), b.0.as_u16()), (200, 200));
    assert_eq!(
        request(&app, Method::PUT, ADMIN, "", Some(json!({})))
            .await
            .0,
        200
    );
    let path = format!("/api/resources/{first}");
    let (write, delete) = tokio::join!(
        request(&app, Method::PUT, ADMIN, "", payload(first, &second)),
        request(&app, Method::DELETE, &path, "", None),
    );
    match (write.0.as_u16(), delete.0.as_u16()) {
        (200, 409) => {
            let data = get(&app, PUBLIC, "").await;
            let slot = data["appearance"]["logoUrl"].as_str().unwrap();
            assert_eq!(raw(&app, Method::GET, slot, "").await.2, png());
        }
        (400, 200) => {
            assert_eq!(
                get(&app, PUBLIC, "").await["appearance"]["logoConfigured"],
                false
            );
            assert!(
                repo::get_resource(db.pool(), &workspace, first)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        _ => panic!("外观绑定和资源删除必须互斥 {write:?} {delete:?}"),
    }
    db.pool().close().await;
}
