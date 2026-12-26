use super::*;
use crate::security::{RateLimiter, SecurityConfig};
use axum::{
    Router,
    Json,
    body::{Body, Bytes, to_bytes},
    http::{Request, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use beeftv_agent::AgentRuntime;
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use uuid::Uuid;
mod wallet;

const KEY: &str = "fixture-key-is-private";
const DEVICE: &str = "opaque-authorization-";
const ERROR_URL: &str = "https://upstream.invalid/?secret=not-for-browser";

#[derive(Default)]
struct Upstream {
    origin: String,
    issued: usize,
    polled: usize,
    acknowledged: usize,
    catalog: usize,
    prices: usize,
    cancelled: usize,
    removed: usize,
    unexpected: usize,
}

async fn serve(
    State(state): State<Arc<Mutex<Upstream>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let mut up = state.lock().unwrap();
    let path = uri.path();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let private = path.starts_with("/v1/");
    if private {
        assert_eq!(headers[AUTHORIZATION], format!("Bearer {KEY}"));
    } else {
        assert!(!headers.contains_key(AUTHORIZATION));
    }
    if path.starts_with("/v1/beeftv/topup/") {
        return wallet::serve(&up.origin, method, path, &json);
    }
    let code = format!("{DEVICE}{}", up.issued);
    if path.starts_with("/api/oauth/device/") {
        assert_eq!(json["client_id"], "beeftv-enterprise-v1");
        if path.ends_with("/token") && json["device_code"] == format!("{DEVICE}2") {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"authorization_pending"})),
            )
                .into_response();
        }
        if !path.ends_with("/code") {
            assert_eq!(json["device_code"], code);
        }
    }
    let failure = || {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":KEY,"device_code":code,"endpoint":ERROR_URL})),
        )
            .into_response()
    };
    match (method,path) {
        (Method::POST,"/api/oauth/device/code")=>{
            assert_eq!(json["scope"],"inference");
            up.issued+=1;
            if up.issued==6 {
                return (StatusCode::TEMPORARY_REDIRECT,[("location","/should-not-follow")]).into_response();
            }
            let verification=if up.issued==3 {ERROR_URL.to_owned()}else{format!("{}/desktop-auth?user_code=ABCD",up.origin)};
            Json(json!({"device_code":format!("{DEVICE}{}",up.issued),"user_code":"ABCD",
                "verification_uri_complete":verification,"interval":1,"expires_in":30})).into_response()
        }
        (Method::POST,"/api/oauth/device/token")=>{
            up.polled+=1;
            if up.polled==1 {
                return (StatusCode::BAD_REQUEST,Json(json!({"error":"authorization_pending"}))).into_response();
            }
            let base=if up.issued==4 { ERROR_URL.to_owned() } else { format!("{}/v1",up.origin) };
            Json(json!({"account":{"id":"31","username":"example","api_key":KEY},
                "token_id":13,"api_key":KEY,"market":"enterprise","group":"enterprise",
                "base_url":base,"balance_cny":"3.21","key_name":"fixture"})).into_response()
        }
        (Method::POST,"/api/oauth/device/complete")=>{
            up.acknowledged+=1;
            if up.acknowledged==1 {return failure();}
            Json(json!({"success":true})).into_response()
        }
        (Method::GET,"/v1/models")=>{
            assert!(up.acknowledged>=2,"目录读取必须发生在服务端确认之后");
            up.catalog+=1;
            if matches!(up.catalog,3|4) {return failure();}
            if up.catalog==6 {return (StatusCode::UNAUTHORIZED, KEY).into_response();}
            Json(json!({"data":[
                {"id":"still","model_type":"image","display_name":"场景","supported_endpoint_types":["images.generations"],
                    "image_capabilities_version":"image-v1","image_capabilities":{
                        "references":{"promptMaxChars":4000,"maxImages":4,"maxImageBytes":65536,"maskSupported":false},
                        "maxOutputs":2,"size":{"parameter":"size","allowCustom":false,"values":["1:1"],"default":"1:1"},
                        "quality":{"supported":false,"default":"auto"},
                        "transparentBackground":{"supported":false},"responseFormat":{"supported":false},"outputFormat":{"supported":false}
                    }},
                {"id":"still","model_type":"text"},
                {"id":"asr","supported_endpoint_types":["audio.transcriptions"]},
                {"id":"motion","supported_endpoint_types":["videos"],"video_pricing":{
                    "currency":"CNY","mode":"seconds","rates":{"720p":{"output":0.45}}}},
                {"id":"chat","supported_endpoint_types":["chat.completions"]}
            ]})).into_response()
        }
        (Method::GET,"/api/enterprise/catalog")=>{
            up.prices+=1;
            if up.prices==2 {return failure();}
            Json(json!({"success":true,"data":{"currency":"CNY","models":[
                {"model_name":"still","mode":"per_request","per_request_cny":0.12,"api_key":KEY,"device_code":code,"error":ERROR_URL}
            ]}})).into_response()
        }
        (Method::GET,"/v1/beeftv/connection")=>{
            Json(json!({"account":{"id":31,"username":"user","extra":KEY},"token_id":"13","balance_cny":"9.12"})).into_response()
        }
        (Method::DELETE,"/v1/beeftv/connection")=>{
            up.removed+=1;
            StatusCode::NO_CONTENT.into_response()
        }
        (Method::POST,"/api/oauth/device/cancel")=>{
            up.cancelled+=1;
            StatusCode::NO_CONTENT.into_response()
        }
        _=>{
            up.unexpected+=1;
            failure()
        }
    }
}

async fn test_state(dir: &Path) -> AppState {
    let db = Database::open(&DbConfig {
        data_dir: dir.to_owned(),
        dsn: Some("sqlite::memory:".into()),
    })
    .await
    .unwrap();
    db.ensure_core_tables().await.unwrap();
    let workspace_id = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(dir);
    let plugin_registry = PluginRegistry::with_builtins();
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        1,
    );
    let agent = AgentRuntime::new(WorkspaceOps::new(
        db.clone(),
        workspace_id.clone(),
        Some(worker.clone()),
    ));
    AppState {
        db,
        workspace_id,
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    }
}

fn no_secrets(raw: &str) {
    for wanted in [KEY, DEVICE, ERROR_URL] {
        assert!(!raw.contains(wanted));
    }
}

async fn invoke(router: &Router, suffix: &str, ok: bool) -> Value {
    let method = if suffix.starts_with('/') {
        Method::POST
    } else {
        Method::GET
    };
    let req = Request::builder()
        .method(method)
        .uri(format!("/beeftv/connection{suffix}"))
        .body(Body::empty())
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    no_secrets(std::str::from_utf8(&body).unwrap());
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status.is_success(), ok, "{suffix} {status} {json}");
    assert_eq!(json["code"] == 0, ok);
    json["data"].clone()
}

async fn wait_for(router: &Router, expected: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let value = invoke(router, "", true).await;
            if value["state"] == expected {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("未进入 {expected}"))
}

fn verify_storage(dir: &Path) {
    let raw = fs::read_to_string(dir.join("beeftv-connection.json")).unwrap();
    assert!(raw.starts_with(beeftv_core::crypto::PREFIX));
    no_secrets(&raw);
}

async fn exercise(origin: &str) {
    assert!(origin.starts_with("http://127.0.0.1:"));
    assert_eq!(connection::origin().unwrap(), origin);
    let root = std::env::temp_dir().join(format!("beeftv-c09-{}", Uuid::new_v4()));
    let state = test_state(&root).await;
    let app = routes().with_state(state.clone());
    let dir = root.join("system-config");
    let system = app.clone().layer(Extension(SystemModels(dir.clone())));
    assert_eq!(invoke(&system, "", true).await["state"], "disconnected");
    invoke(&system, "/models", false).await;
    let start = invoke(&system, "/start", true).await;
    assert_eq!(start["state"], "pending");
    assert_eq!(start["userCode"], "ABCD");
    assert_eq!(
        start["verificationUri"],
        format!("{origin}/desktop-auth?user_code=ABCD")
    );
    verify_storage(&dir);
    assert!(connection::resolve(&dir).is_err());
    let ready = wait_for(&system, "connected").await;
    assert_eq!(ready["hasCredential"], true);
    assert_eq!(ready["account"]["id"], "31");
    assert_eq!(ready["tokenId"], "13");
    assert_eq!(ready["balanceCny"], "3.21");
    verify_storage(&dir);
    assert_eq!(invoke(&app, "", true).await["state"], "disconnected");
    assert!(connection::resolve(&root).is_err());
    assert_eq!(connection::resolve(&dir).unwrap().api_key, KEY);
    let view = invoke(&system, "?refresh=1", true).await;
    assert_eq!(view["balanceCny"], "9.12");
    wallet::verify(&dir, origin, &app).await;
    let catalog = cached_catalog(&dir).unwrap().unwrap();
    let fingerprints = current_fingerprints(&dir).unwrap();
    assert_eq!(catalog["connectionFingerprint"], fingerprints.0);
    assert_eq!(catalog["targetFingerprint"], fingerprints.1);
    assert_eq!(catalog["models"].as_array().unwrap().len(), 4);
    assert_eq!(catalog["models"][0]["pricing"]["per_request_cny"], 0.12);
    assert_eq!(
        catalog["models"][1]["supportedEndpointTypes"][0],
        "audio.transcriptions"
    );
    assert_eq!(catalog["models"][2]["protocol"], "openai-videos");
    assert_eq!(
        catalog["models"][2]["videoPricing"]["rates"]["720p"]["output"],
        0.45
    );
    assert_eq!(catalog["models"][3]["protocol"], "chat-completion");
    let mut config = json!({"channels":[{"id":"beeftv","models":["hijacked"]},{"id":"custom"},{"id":"spoof","credentialRef":"beeftv"}]});
    project_catalog(&dir, &mut config).unwrap();
    assert_eq!(config["channels"].as_array().unwrap().len(), 2);
    let channel = &config["channels"][0];
    assert_eq!(channel["models"], json!(["still", "motion", "chat"]));
    assert_eq!(channel["credentialRef"], "beeftv");
    assert_eq!(channel["modelProfiles"][0]["protocol"], "openai-image");
    assert_eq!(
        channel["modelProfiles"][0]["capabilityConfig"]["image"]["maxOutputs"],
        2
    );
    assert_eq!(
        channel["modelProfiles"][0]["pricing"]["per_request_cny"],
        0.12
    );
    no_secrets(&config.to_string());
    use beeftv_domain::pricing::{Catalog, Target, reference_prices, transcription_models};
    let stored = beeftv_core::model_config::StoredModelConfig {
        config: config.clone(),
        revision: 1,
        health: "ok",
    };
    let offer = reference_prices(
        &Catalog::from_config(&stored),
        &[Target {
            model_key: "beeftv::still".into(),
            kind: "image".into(),
            ..Target::default()
        }],
    )
    .unwrap();
    assert_eq!(offer["items"][0]["amount"], 0.12);
    assert_eq!(transcription_models(&catalog)[0]["id"], "asr");

    let no_prices = invoke(&system, "/models", true).await;
    assert!(no_prices["models"][0]["pricing"].is_null());
    assert!(no_prices.get("connectionFingerprint").is_none());
    invoke(&system, "/models", false).await;
    let mut stale = Snapshot::load(&dir).unwrap();
    let legacy = dir.join("legacy");
    fs::create_dir_all(&legacy).unwrap();
    let mut previous = serde_json::to_value(&stale).unwrap();
    previous["encryptedApiKey"] = json!(beeftv_core::crypto::encrypt(&legacy, KEY).unwrap());
    previous["catalog"]["models"][0]["id"] = json!("injected");
    let plain = serde_json::to_string(&previous).unwrap();
    no_secrets(&plain);
    fs::write(legacy.join("beeftv-connection.json"), plain).unwrap();
    assert!(cached_catalog(&legacy).unwrap().is_none());
    assert_eq!(Snapshot::load(&legacy).unwrap().status, "catalog_failed");
    assert_eq!(connection::resolve(&legacy).unwrap().api_key, KEY);
    let result = invoke(&system, "/disconnect", true).await;
    assert_eq!(result["state"], "disconnected");
    assert!(stale.store(&dir, stale.revision).is_err());
    assert!(connection::resolve(&dir).is_err());
    assert!(cached_catalog(&dir).unwrap().is_none());
    project_catalog(&dir, &mut config).unwrap();
    assert_eq!(config["channels"], json!([{"id":"custom"}]));

    invoke(&system, "/start", true).await;
    assert_eq!(invoke(&system, "/cancel", true).await["state"], "cancelled");
    invoke(&system, "/start", false).await;
    assert_eq!(invoke(&system, "", true).await["state"], "cancelled");
    invoke(&system, "/start", true).await;
    wait_for(&system, "rejected").await;
    assert!(connection::resolve(&dir).is_err());
    invoke(&system, "/start", true).await;
    let failed = wait_for(&system, "catalog_failed").await;
    assert_eq!(failed["hasCredential"], true);
    assert!(cached_catalog(&dir).unwrap().is_none());
    invoke(&system, "/models", true).await;
    assert_eq!(invoke(&system, "", true).await["state"], "connected");
    invoke(&system, "/models", false).await;
    assert_eq!(invoke(&system, "", true).await["state"], "revoked");
    assert!(cached_catalog(&dir).unwrap().is_none());
    assert!(connection::resolve(&dir).is_err());
    invoke(&system, "/start", false).await;
    verify_storage(&dir);
    assert!(
        repo::list_tasks(state.db.pool(), &state.workspace_id, None, false, 1)
            .await
            .unwrap()
            .is_empty()
    );
    state.worker.shutdown();
    state.db.pool().close().await;
    fs::remove_dir_all(&root).unwrap();
}

// 隔离测试进程的环境变量，避免并行用例意外切换上游。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_device_authorization_and_catalog() {
    const LOCAL: &str = "BEEFTV_TEST_ONLY_DEVICE_LOOPBACK";
    if let Ok(origin) = std::env::var(LOCAL) {
        exercise(&origin).await;
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Arc::new(Mutex::new(Upstream {
        origin: origin.clone(),
        ..Upstream::default()
    }));
    let server = Router::new().fallback(serve).with_state(fixture.clone());
    let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "routes_connection::tests::managed_device_authorization_and_catalog",
            "--exact",
            "--nocapture",
        ])
        .env(LOCAL, &origin)
        .env("BEEFTV_ENTERPRISE_TEST_ORIGIN", &origin)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    handle.abort();
    assert!(status.success());
    let up = fixture.lock().unwrap();
    assert_eq!(up.unexpected, 0);
    assert_eq!(up.issued, 6);
    assert_eq!(up.acknowledged, 3);
    assert_eq!(up.catalog, 6);
    assert_eq!(up.prices, 3);
    assert_eq!(up.cancelled, 1);
    assert_eq!(up.removed, 1);
}

#[test]
fn authorization_link_must_stay_on_device_origin() {
    let root = "https://service.invalid";
    for uri in [
        "https://elsewhere.invalid/desktop-auth",
        "https://service.invalid/desktop-auth-entry",
        "https://service.invalid/desktop-auth?code=private-code",
        "https://service.invalid/desktop-auth?device_code=x",
        "https://user@service.invalid/desktop-auth",
    ] {
        assert!(device::verify_uri(root, uri, "private-code").is_err());
    }
    device::verify_uri(
        root,
        "https://service.invalid/desktop-auth?user_code=show",
        "private-code",
    )
    .unwrap();
}
