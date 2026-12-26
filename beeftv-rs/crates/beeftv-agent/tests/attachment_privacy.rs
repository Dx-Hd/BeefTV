use axum::{Json, Router, routing::post};
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_agent::attachments::{Prepared, privacy::Policy};
use beeftv_core::{connection, crypto, model_config};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::r2;
use beeftv_providers::client::SafeHttpClient;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use tokio::sync::mpsc;
use uuid::Uuid;

const CURRENT: &str = "primary-credential-fixture";
const OTHER: &str = "alternate-credential-fixture";

async fn configured() -> Database {
    let dir = std::env::temp_dir().join(format!("assistant-redaction-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(&dir))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let rev = model_config::load(&dir).unwrap().revision;
    model_config::save(
        &dir,
        json!({"channels":[
        {"id":"one","apiKey":CURRENT,"enabled":true},
        {"id":"two","apiKey":OTHER,"secretKey":"second-secret-fixture","enabled":false,
            "headers":[{"key":"X-Private","value":"Bearer custom-header-fixture"}]}]}),
        rev,
    )
    .unwrap();
    connection::Snapshot {
        encrypted_api_key: crypto::encrypt(&dir, "official-credential-fixture").unwrap(),
        ..connection::Snapshot::empty("connected")
    }
    .store(&dir, 0)
    .unwrap();
    r2::save_config(
        &dir,
        r2::ReferenceStorageConfig {
            endpoint: "https://example.invalid".into(),
            bucket: "fixture".into(),
            access_key_id: "access-id-fixture".into(),
            secret_access_key: "storage-secret-fixture".into(),
            ..Default::default()
        },
    )
    .unwrap();
    std::fs::write(dir.join("agent_owner_token"), "owner-token-fixture").unwrap();
    for owner in ["own", "other"] {
        repo::upsert_provider_setting(
            db.pool(),
            owner,
            repo::UpsertProviderSettingInput {
                id: None,
                provider: "chat".into(),
                name: "fixture".into(),
                base_url: "https://example.invalid".into(),
                api_key_encrypted: Some(
                    crypto::encrypt(&dir, &format!("old-{owner}-key")).unwrap(),
                ),
                secret_key_encrypted: Some(
                    crypto::encrypt(&dir, &format!("old-{owner}-secret")).unwrap(),
                ),
                default_model: "example".into(),
                extra_json: json!({"pluginId":"sample"}).to_string(),
                enabled: true,
            },
        )
        .await
        .unwrap();
    }
    db
}
async fn close(db: Database) {
    db.pool().close().await;
    std::fs::remove_dir_all(db.data_dir()).unwrap();
}

#[tokio::test]
async fn workspace_secret_sources_and_nested_tool_output_stay_private() {
    let db = configured().await;
    let policy = Policy::for_workspace(&db, "own").await.unwrap();
    for value in [
        CURRENT,
        OTHER,
        "second-secret-fixture",
        "official-credential-fixture",
        "access-id-fixture",
        "storage-secret-fixture",
        "custom-header-fixture",
        "old-own-key",
        "old-own-secret",
        "owner-token-fixture",
        "http://[::1]/file",
        "https://example.invalid/?sig=secret",
    ] {
        let error = policy.checked(value).unwrap_err();
        assert!(!error.to_string().contains(value));
        let doc = json!({"safe":"原文","value":format!("正文 {value}"),"nested":json!({"safe":1,"note":value}).to_string()});
        let clean = policy.cleaned(&doc);
        assert_eq!(clean["safe"], "原文");
        assert!(!clean.to_string().contains(value));
    }
    assert!(policy.checked("old-other-key").is_ok());
    assert!(policy.checked("sample").is_ok());
    assert!(policy.checked(&STANDARD.encode(sample().1)).is_err());
    let clean=policy.cleaned(&json!({"entry":{"apiKey":"x","headers":[1],"visible":true},"extraJson":"{\"secretKey\":\"y\",\"scene\":2}"}));
    assert_eq!(clean["entry"], json!({"visible":true}));
    assert_eq!(clean["extraJson"], "{\"scene\":2}");
    close(db).await;
}

fn sample() -> (Value, Vec<u8>) {
    let mut raw = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 4, image::Rgb([87, 35, 211]))
        .write_to(&mut raw, image::ImageFormat::Png)
        .unwrap();
    let bytes = raw.into_inner();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let source = json!({"canvasId":"canvas","nodeId":"sample","assetId":"","resourceId":"resource","version":digest,"startMs":0,"endMs":0});
    let result = json!({"source":source,"content":[{"type":"image","mimeType":"image/png","sha256":digest,"source":source,"data":STANDARD.encode(&bytes)}]});
    (result, bytes)
}

#[test]
fn tool_rejects_wrong_source_and_removes_payload_on_every_outcome() {
    for (pointer, bad) in [
        ("/content/0/source/resourceId", json!("other")),
        ("/content/0/source/startMs", json!(-1)),
        ("/content/0/source/version", json!("0".repeat(64))),
        ("/content/0/sha256", json!("1".repeat(64))),
        ("/content/0/data", json!("file:///tmp/never-read")),
        ("/content/0/type", json!("audio")),
        ("/content/0/mimeType", json!("image/jpeg")),
    ] {
        let mut prepared = Prepared::default();
        let (mut tool, _) = sample();
        *tool.pointer_mut(pointer).unwrap() = bad;
        assert!(prepared.absorb_tool("media_inspect", &mut tool).is_err());
        assert!(tool["content"].is_null());
        let mut messages = [json!({"role":"user","content":"原文"})];
        prepared.apply(&mut messages).unwrap();
        assert_eq!(messages[0]["content"], "原文");
    }
}

#[tokio::test]
async fn stream_does_not_emit_private_deltas_or_relay_secrets_in_system_and_tool_messages() {
    let db = configured().await;
    let policy = Policy::for_workspace(&db, "own").await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::channel::<Value>(8);
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(req): Json<Value>| async move {
            let which = req["model"].as_str().unwrap().to_owned();
            tx.send(req).await.unwrap();
            let events = match which.as_str() {
                "safe" => vec![
                    json!({"content":"开场，alternate-cred"}),
                    json!({"content":"ential-fixture。"}),
                    json!({"content":"primary-cred"}),
                    json!({"content":"ential-fixture"}),
                ],
                "private" => vec![
                    json!({"content":"http://12"}),
                    json!({"content":"7.0.0.1/private"}),
                ],
                "tool" => vec![
                    json!({"tool_calls":[{"index":0,"type":"function","id":"call","function":{
                "name":"inspect","arguments":json!({"message":OTHER}).to_string()}}]}),
                ],
                _ => panic!("unexpected request"),
            };
            let mut out = String::new();
            for delta in events {
                out.push_str(&format!(
                    "data: {}\n\n",
                    json!({"choices":[{"delta":delta}]})
                ))
            }
            out.push_str("data: [DONE]\n\n");
            ([("content-type", "text/event-stream")], out)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = SafeHttpClient::from_env().unwrap();
    let mut prepared = Prepared::default();
    let (mut evidence, actual) = sample();
    prepared
        .absorb_tool("media_overview", &mut evidence)
        .unwrap();
    assert!(evidence["content"][0].get("data").is_none());
    let (mut switched, _) = sample();
    switched["source"]["canvasId"] = json!("different");
    switched["content"][0]["source"]["canvasId"] = json!("different");
    assert!(
        prepared
            .absorb_tool("media_inspect", &mut switched)
            .is_err()
    );
    assert!(switched["content"].is_null());
    let mut messages = [
        json!({"role":"system","content":"仅分析已授权画面"}),
        json!({"role":"user","content":"请检查素材"}),
        json!({"role":"tool","tool_call_id":"tool","content":policy.cleaned(&evidence).to_string()}),
    ];
    prepared.apply(&mut messages).unwrap();
    let mut delivered = String::new();
    let answer = policy
        .stream(&client, &base, CURRENT, "safe", &messages, &[], |delta| {
            delivered.push_str(&delta);
            async { Ok(()) }
        })
        .await
        .unwrap();
    assert_eq!(delivered, "开场，[已隐藏]。[已隐藏]");
    assert_eq!(answer.content, delivered);
    let wire = rx.recv().await.unwrap();
    let parts = wire["messages"][1]["content"].as_array().unwrap();
    assert!(parts.iter().any(|p| p["image_url"]["url"]
        == format!("data:image/png;base64,{}", STANDARD.encode(actual.clone()))));
    assert!(
        !wire["messages"][2]["content"]
            .as_str()
            .unwrap()
            .contains(&STANDARD.encode(&actual))
    );
    for name in ["private", "tool"] {
        let mut chunks = String::new();
        let failure = policy
            .stream(
                &client,
                &base,
                CURRENT,
                name,
                &messages,
                &[json!({"type":"function","function":{"name":"inspect"}})],
                |delta| {
                    chunks.push_str(&delta);
                    async { Ok(()) }
                },
            )
            .await
            .unwrap_err();
        assert!(chunks.is_empty());
        assert!(!failure.to_string().contains(OTHER));
        rx.recv().await.unwrap();
    }
    for role in ["system", "tool"] {
        let result = policy
            .stream(
                &client,
                &base,
                CURRENT,
                "never",
                &[json!({"role":role,"content":OTHER})],
                &[],
                |_| async { Ok(()) },
            )
            .await;
        assert!(result.is_err());
    }
    assert!(rx.try_recv().is_err());
    server.abort();
    close(db).await;
}
