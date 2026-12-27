use super::*;

#[tokio::test]
async fn resources_multipart_upload_envelope_and_r2_proxy() {
    use axum::{
        Router, body::Bytes, extract::Path as AxumPath, http::HeaderMap, response::IntoResponse,
        routing::put,
    };
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    let s3_store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let s3_put = Arc::clone(&s3_store);
    let s3_get = Arc::clone(&s3_store);
    let s3_del = Arc::clone(&s3_store);

    let mock_router = Router::new().route(
        "/{bucket}/{*key}",
        put(
            move |AxumPath((bucket, key)): AxumPath<(String, String)>, body: Bytes| {
                let st = Arc::clone(&s3_put);
                async move {
                    st.lock()
                        .unwrap()
                        .insert(format!("{bucket}/{key}"), body.to_vec());
                    StatusCode::OK
                }
            },
        )
        .get(
            move |AxumPath((bucket, key)): AxumPath<(String, String)>, headers: HeaderMap| {
                let st = Arc::clone(&s3_get);
                async move {
                    let Some(data) = st.lock().unwrap().get(&format!("{bucket}/{key}")).cloned()
                    else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && range == "bytes=0-3"
                    {
                        let slice = data[..data.len().min(4)].to_vec();
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                                (
                                    header::CONTENT_RANGE,
                                    format!("bytes 0-{}/{}", slice.len() - 1, data.len()),
                                ),
                            ],
                            slice,
                        )
                            .into_response();
                    }
                    (StatusCode::OK, [(header::CONTENT_TYPE, "image/png")], data).into_response()
                }
            },
        )
        .delete(move |AxumPath((bucket, key)): AxumPath<(String, String)>| {
            let st = Arc::clone(&s3_del);
            async move {
                st.lock().unwrap().remove(&format!("{bucket}/{key}"));
                StatusCode::NO_CONTENT
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let dir = std::env::temp_dir().join(format!("beeftv-api-res-proxy-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(&dir);
    let plugin_registry = PluginRegistry::with_builtins();
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        1,
    );
    let ops = WorkspaceOps::new(db.clone(), ws.id.clone(), Some(worker.clone()));
    let agent = AgentRuntime::new(ops);
    let app = build_router(AppState {
        db: db.clone(),
        workspace_id: ws.id.clone(),
        text_replay,
        storage,
        plugin_registry,
        worker: worker.clone(),
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    });

    let r2_save = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings/reference-storage")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "enabled": true,
                        "endpoint": mock_base,
                        "bucket": "beeftv-proxy-test",
                        "region": "auto",
                        "accessKeyId": "r2-ak",
                        "secretAccessKey": "r2-sk",
                        "publicBaseURL": ""
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2_save.status(), StatusCode::OK);

    // Put metadata text fields BEFORE the file part to guard against field-order regressions.
    let file_bytes: Vec<u8> = b"PNG-BYTES-FOR-PROXY-CHECK".to_vec();
    let boundary = "----beeftv-test-boundary";
    let mut body = Vec::new();
    for (name, val) in [("kind", "image"), ("width", "640"), ("height", "360")] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"ref.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let upload_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/resources")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload_resp.status(), StatusCode::OK);
    let upload_json = read_json(upload_resp).await;
    let res_obj = &upload_json["data"]["resource"];
    let res_id = res_obj["id"].as_str().expect("resource id").to_string();
    assert_eq!(res_obj["width"], 640);
    assert_eq!(res_obj["height"], 360);
    assert_eq!(res_obj["provider"], "local");
    assert!(s3_store.lock().unwrap().is_empty());
    let local = repo::get_resource(db.pool(), &ws.id, &res_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        LocalResourceStore::from_data_dir(&dir)
            .read_bytes(&local.object_key)
            .await
            .unwrap(),
        file_bytes
    );

    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_json = read_json(get_resp).await;
    assert_eq!(get_json["data"]["resource"]["id"], res_id);

    // 旧版本已经存在的对象必须继续支持分片读取，但绝不能被另一个桶内的同名对象顶替。
    let old = |id: &str, kind: &str, mime: &str, len: usize| repo::CreateResourceInput {
        id: Some(id.to_owned()),
        kind: kind.to_owned(),
        provider: "s3".into(),
        object_key: format!("beeftv/resources/{}/{id}", ws.id),
        public_url: String::new(),
        mime_type: mime.to_owned(),
        size: len as i64,
        width: 0,
        height: 0,
        duration_ms: 0,
        etag: String::new(),
    };
    let bucket = "beeftv-proxy-test";
    let record = repo::create_stored_resource(
        db.pool(),
        &ws.id,
        old("older-image", "image", "image/png", file_bytes.len()),
        &mock_base,
        bucket,
    )
    .await
    .unwrap();
    let key = format!("{bucket}/{}", record.object_key);
    let wrong = format!("new-test-bucket/{}", record.object_key);
    s3_store
        .lock()
        .unwrap()
        .insert(key.clone(), file_bytes.clone());
    s3_store
        .lock()
        .unwrap()
        .insert(wrong.clone(), b"different-object".to_vec());
    let res_id = record.id;
    // proxy=1 streams bytes directly with 200 OK instead of 302 redirect.
    let proxy_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}/file?proxy=1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_resp.status(), StatusCode::OK);
    let proxy_bytes = axum::body::to_bytes(proxy_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&proxy_bytes[..], &file_bytes[..]);

    // proxy=1 forwards Range header and preserves 206 Partial Content.
    let range_proxy_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}/file?proxy=1"))
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_proxy_resp.status(), StatusCode::PARTIAL_CONTENT);
    let range_proxy_bytes = axum::body::to_bytes(range_proxy_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&range_proxy_bytes[..], &file_bytes[..4]);

    // Private-bucket images stream directly (200 OK) even without proxy=1 to avoid CORS failures.
    let img_content_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{res_id}/content"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(img_content_resp.status(), StatusCode::OK);
    let img_content_bytes = axum::body::to_bytes(img_content_resp.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&img_content_bytes[..], &file_bytes[..]);

    // Video resources in private buckets still redirect (302 Found) unless proxy=1 or Sec-Fetch-Mode: cors.
    let vid_boundary = "----beeftv-test-vid-boundary";
    let vid_bytes: Vec<u8> = b"MP4-BYTES-FOR-REDIRECT".to_vec();
    let mut vid_body = Vec::new();
    vid_body.extend_from_slice(
        format!(
            "--{vid_boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nvideo\r\n--{vid_boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.mp4\"\r\nContent-Type: video/mp4\r\n\r\n"
        )
        .as_bytes(),
    );
    vid_body.extend_from_slice(&vid_bytes);
    vid_body.extend_from_slice(format!("\r\n--{vid_boundary}--\r\n").as_bytes());
    let vid_upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/resources")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={vid_boundary}"),
                )
                .body(Body::from(vid_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vid_upload.status(), StatusCode::OK);
    let vid_id = read_json(vid_upload).await["data"]["resource"]["id"]
        .as_str()
        .expect("video resource id")
        .to_string();

    let new_video = repo::get_resource(db.pool(), &ws.id, &vid_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new_video.provider, "local");
    assert_eq!(s3_store.lock().unwrap().len(), 2);
    let legacy = repo::create_stored_resource(
        db.pool(),
        &ws.id,
        old("older-video", "video", "video/mp4", vid_bytes.len()),
        &mock_base,
        bucket,
    )
    .await
    .unwrap();
    s3_store
        .lock()
        .unwrap()
        .insert(format!("{bucket}/{}", legacy.object_key), vid_bytes);
    let vid_id = legacy.id;
    let redir_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{vid_id}/content"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redir_resp.status(), StatusCode::FOUND);

    assert!(
        redir_resp.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .contains("X-Amz-Signature=")
    );
    let cors_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/resources/{vid_id}/content"))
                .header("sec-fetch-mode", "cors")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cors_resp.status(), StatusCode::OK);

    let boot_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/workspace/bootstrap")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(boot_resp.status(), StatusCode::OK);
    let boot_json = read_json(boot_resp).await;
    assert_eq!(boot_json["data"]["capabilities"]["backendResources"], true);

    assert_eq!(boot_json["data"]["runtimeLimits"]["activeTaskLimit"], 1);
    let original = beeftv_media::r2::load_config(&dir).unwrap();
    for change in 0..3 {
        let mut modified = original.clone();
        match change {
            0 => modified.bucket = "new-test-bucket".into(),
            1 => modified.endpoint = format!("{mock_base}/changed"),
            _ => modified.enabled = false,
        }
        beeftv_media::r2::save_config(&dir, modified).unwrap();
        for (method, tail) in [(Method::GET, "/file"), (Method::DELETE, "")] {
            let req = Request::builder()
                .method(method)
                .uri(format!("/api/resources/{res_id}{tail}"))
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::CONFLICT
            );
        }
        assert!(
            repo::get_resource(db.pool(), &ws.id, &res_id)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(s3_store.lock().unwrap()[&wrong], b"different-object");
        assert_eq!(s3_store.lock().unwrap()[&key], file_bytes);
    }
    beeftv_media::r2::save_config(&dir, original).unwrap();
    let req = Request::delete(format!("/api/resources/{res_id}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(!s3_store.lock().unwrap().contains_key(&key));
    assert_eq!(s3_store.lock().unwrap()[&wrong], b"different-object");

    mock_task.abort();
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
