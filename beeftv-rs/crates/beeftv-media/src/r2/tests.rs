use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn config_encryption_roundtrip_and_secret_preservation() {
    let dir = std::env::temp_dir().join(format!("beeftv-r2-cfg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let pub1 = save_config(
        &dir,
        ReferenceStorageConfig {
            enabled: true,
            endpoint: "https://acct.r2.cloudflarestorage.com".into(),
            bucket: "beeftv-media".into(),
            region: "auto".into(),
            access_key_id: "r2-ak".into(),
            secret_access_key: "r2-sk-secret".into(),
            public_base_url: "https://cdn.example.com".into(),
        },
    )
    .unwrap();
    assert!(pub1.has_secret);

    let raw_disk = std::fs::read_to_string(dir.join(CONFIG_FILENAME)).unwrap();
    assert!(!raw_disk.contains("r2-sk-secret"));
    assert!(raw_disk.contains("enc:v1:"));

    // Saving with empty secret & same access_key_id preserves old secret
    let pub2 = save_config(
        &dir,
        ReferenceStorageConfig {
            enabled: true,
            endpoint: "https://acct.r2.cloudflarestorage.com".into(),
            bucket: "beeftv-media".into(),
            region: "auto".into(),
            access_key_id: "r2-ak".into(),
            secret_access_key: String::new(),
            public_base_url: "https://cdn.example.com".into(),
        },
    )
    .unwrap();
    assert!(pub2.has_secret);
    assert_eq!(load_config(&dir).unwrap().secret_access_key, "r2-sk-secret");

    let url = presign_s3_get_url(
        &load_config(&dir).unwrap(),
        "beeftv/resources/u/1.png",
        3600,
        Utc::now(),
    )
    .unwrap();
    assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
    assert!(url.contains("X-Amz-Expires=3600"));
    assert!(url.contains("X-Amz-Signature="));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn object_endpoint_url_deduplicates_bucket_path_suffix() {
    let base_cfg = ReferenceStorageConfig {
        enabled: true,
        endpoint: "https://acct.r2.cloudflarestorage.com".into(),
        bucket: "my-bucket".into(),
        region: "auto".into(),
        access_key_id: "ak".into(),
        secret_access_key: "sk".into(),
        public_base_url: String::new(),
    };
    let suffix_cfg = ReferenceStorageConfig {
        endpoint: "https://acct.r2.cloudflarestorage.com/my-bucket".into(),
        ..base_cfg.clone()
    };
    assert_eq!(
        object_endpoint_url(&base_cfg, "beeftv/test.png")
            .unwrap()
            .as_str(),
        "https://acct.r2.cloudflarestorage.com/my-bucket/beeftv/test.png"
    );
    assert_eq!(
        object_endpoint_url(&suffix_cfg, "beeftv/test.png")
            .unwrap()
            .as_str(),
        "https://acct.r2.cloudflarestorage.com/my-bucket/beeftv/test.png"
    );
}

#[test]
fn extract_s3_error_code_parses_r2_xml() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?><Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>"#;
    assert_eq!(extract_s3_error_code(xml).as_deref(), Some("AccessDenied"));
    assert_eq!(extract_s3_error_code("<html>bad</html>"), None);
    assert_eq!(
        extract_s3_error_code("<Error><Code>bad code with spaces</Code></Error>"),
        None
    );
}

#[tokio::test]
async fn mock_s3_upload_connectivity_and_delete() {
    let store: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let store_bg = Arc::clone(&store);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&store_bg);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let target = parts.next().unwrap_or("/");
                let path = target.split('?').next().unwrap_or("/");
                let content_len: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body =
                    buf[header_end..header_end + content_len.min(buf.len() - header_end)].to_vec();
                let has_sig = head.to_ascii_lowercase().contains("aws4-hmac-sha256")
                    || target.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256");

                let resp = if !has_sig {
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                } else if method == "PUT" {
                    st.lock().unwrap().insert(path.to_string(), body);
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                } else if method == "GET" {
                    match st.lock().unwrap().get(path).cloned() {
                        Some(data) => format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        )
                        .into_bytes()
                        .into_iter()
                        .chain(data)
                        .collect(),
                        None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    }
                } else if method == "DELETE" {
                    st.lock().unwrap().remove(path);
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                } else {
                    b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                };
                let _ = sock.write_all(&resp).await;
            });
        }
    });

    let cfg = ReferenceStorageConfig {
        enabled: true,
        endpoint: format!("http://{addr}"),
        bucket: "test-bucket".into(),
        region: "auto".into(),
        access_key_id: "ak123".into(),
        secret_access_key: "sk456".into(),
        public_base_url: String::new(),
    };
    let client = SafeHttpClient::from_env().unwrap();
    test_connectivity(&client, &cfg).await.unwrap();
    upload_bytes(
        &client,
        &cfg,
        "beeftv/resources/u/hello.txt",
        b"hello-r2".to_vec(),
        "text/plain",
    )
    .await
    .unwrap();
    assert!(
        delete_object(&client, &cfg, "beeftv/resources/u/hello.txt")
            .await
            .unwrap()
    );
    let dir = std::env::temp_dir().join(format!("beeftv-upload-{}", uuid::Uuid::new_v4()));
    let storage = crate::storage::LocalResourceStore::from_data_dir(&dir);
    let payload = vec![0x42; 192 * 1024 + 1];
    let stored = storage
        .put_bytes("u", "video", None, Some("video/mp4"), &payload)
        .await
        .unwrap();
    let reference = upload_reference(
        &client,
        &cfg,
        &storage,
        &stored.object_key,
        &stored.mime_type,
        stored.size,
        "video",
    )
    .await
    .unwrap();
    let key = Url::parse(&reference).unwrap().path().to_owned();
    let suffix = key.strip_prefix("/test-bucket/beeftv/references/").unwrap();
    let (scope, digest) = suffix.split_once('/').unwrap();
    assert_eq!(scope.len(), 64);
    assert_eq!(digest, sha256_hex(&payload));
    assert_eq!(store.lock().unwrap().get(&key), Some(&payload));
    assert!(reference.contains("X-Amz-Expires=3600"));
    assert!(reference.contains(&key));
    // External deletion does not trigger a network request on a hot hit.
    // Age the receipt to the TTL boundary and verify the object is restored.
    let url = object_endpoint_url(&cfg, key.strip_prefix("/test-bucket/").unwrap()).unwrap();
    let repeat = || {
        upload_reference(
            &client,
            &cfg,
            &storage,
            &stored.object_key,
            &stored.mime_type,
            stored.size,
            "video",
        )
    };
    store.lock().unwrap().remove(&key).unwrap();
    repeat().await.unwrap();
    assert!(!store.lock().unwrap().contains_key(&key));
    reuse::expire(&url);
    repeat().await.unwrap();
    assert_eq!(store.lock().unwrap().get(&key), Some(&payload));
    assert_eq!(
        storage.read_bytes(&stored.object_key).await.unwrap(),
        payload
    );
    let mismatched = ReferenceStorageConfig {
        public_base_url: format!("http://{addr}/wrong-distribution"),
        ..cfg.clone()
    };
    let err = upload_reference(
        &client,
        &mismatched,
        &storage,
        &stored.object_key,
        &stored.mime_type,
        stored.size,
        "video",
    )
    .await
    .unwrap_err();
    assert!(!err.to_string().contains("X-Amz-"));
    assert_eq!(
        storage.read_bytes(&stored.object_key).await.unwrap(),
        payload
    );
    assert!(
        store
            .lock()
            .unwrap()
            .keys()
            .all(|k| k.starts_with("/test-bucket/beeftv/references/"))
    );
    tokio::fs::remove_dir_all(dir).await.unwrap();
    server.abort();
}
