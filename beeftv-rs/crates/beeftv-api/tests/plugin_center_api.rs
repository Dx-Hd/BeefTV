#[path = "plugin_center_api/market.rs"]
mod market;
#[path = "plugin_center_api/personal.rs"]
mod personal;
#[path = "plugin_center_api/restore.rs"]
mod restore;
#[allow(dead_code)]
mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    routes_plugin_center::bootstrap,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo, repo_plugins};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Write},
    path::Path,
};
use support::{register, request};
use tower::ServiceExt;
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

async fn new_db() -> Database {
    let path = std::env::temp_dir().join(format!("beeftv-plugins-{}", Uuid::new_v4()));
    let db = Database::open(&DbConfig::from_data_dir(path))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    db
}

async fn app(db: &Database, bundled: &str) -> (Router, PluginRegistry) {
    let plugin_registry = PluginRegistry::with_builtins();
    bootstrap(db, &plugin_registry, Path::new(bundled))
        .await
        .unwrap();
    let workspace_id = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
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
    (
        build_router(AppState {
            db: db.clone(),
            workspace_id,
            text_replay,
            storage,
            worker,
            agent,
            plugin_registry: plugin_registry.clone(),
            security: SecurityConfig {
                require_auth: true,
                ..Default::default()
            },
            rate_limiter: RateLimiter::new(),
        }),
        plugin_registry,
    )
}

async fn raw(router: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let resp = router.clone().oneshot(req).await.unwrap();
    let (head, body) = resp.into_parts();
    (
        head.status,
        head.headers,
        to_bytes(body, 12 << 20).await.unwrap().to_vec(),
    )
}
async fn upload(router: &Router, user: &str, content: &[u8], name: &str) -> (StatusCode, Value) {
    let (data, kind) = if name.is_empty() {
        (content.to_vec(), "application/octet-stream")
    } else {
        let mut bytes=format!("--abcdef\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
        bytes.extend_from_slice(content);
        bytes.extend_from_slice(b"\r\n--abcdef--\r\n");
        (bytes, "multipart/form-data; boundary=abcdef")
    };
    let req = Request::post("/api/plugins")
        .header("authorization", format!("Bearer {user}"))
        .header("content-type", kind)
        .body(data.into())
        .unwrap();
    let (status, _, bytes) = raw(router, req).await;
    (status, serde_json::from_slice(&bytes).unwrap())
}
async fn get(router: &Router, path: &str, user: &str) -> Value {
    let (status, res) = request(router, Method::GET, path, user, None).await;
    assert_eq!(status, StatusCode::OK, "{path}: {res}");
    res["data"].clone()
}

async fn download_matches(
    router: &Router,
    admin: &str,
    id: &str,
    expected: &[u8],
    checksum: &Value,
) {
    use sha2::{Digest, Sha256};
    let (status, headers, bytes) = raw(
        router,
        Request::get(format!("/api/plugins/{id}/package"))
            .header("authorization", format!("Bearer {admin}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/gzip");
    assert!(
        headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains(&format!("{id}.tgz"))
    );
    assert_eq!(bytes, expected);
    assert_eq!(
        checksum.as_str().unwrap(),
        hex::encode(Sha256::digest(expected))
    );
}

async fn blocked_task(db: &Database, router: &Router, admin: &str, id: &str) {
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", upstream.local_addr().unwrap());
    let (code,v)=request(router,Method::POST,"/api/tasks",admin,Some(json!({
        "type":"canvas_image","operation":"text_to_image","model":"fixture::local","prompt":"test",
        "input":{"mode":"image","config":{"channelId":"fixture","baseUrl":base,"apiKey":"only-fixture","interfaceType":id,"model":"local"}}
    }))).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let task = v["data"]["id"].as_str().unwrap();
    let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();
    let terminal = async {
        loop {
            let row = repo::get_task(db.pool(), &ws.id, task)
                .await
                .unwrap()
                .unwrap();
            if row.status == "failed" {
                break row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    };
    tokio::select! {
        _=upstream.accept()=>panic!("disabled protocol contacted upstream"),
        result=tokio::time::timeout(std::time::Duration::from_secs(8),terminal)=>{
            let row=result.unwrap();
            assert_eq!(row.error_code,"REQUEST_NOT_SENT","{}",row.error);
            assert!(row.error.contains("插件") || row.error.contains("Node"),"{}",row.error);
        }
    }
}
fn manifest(id: &str, provider: &str) -> Value {
    json!({
        "apiVersion":"beeftv.plugin/v2","id":id,"version":"1.0.0","name":"测试包",
        "permissions":["generation.run"], "contributes":{"providers":[{
            "id":provider,"label":"测试协议","legacyAliases":["old-media"],
            "capabilities":["image"],"scopes":["user.custom-channel"],
            "create":{"method":"POST","path":"/v1/test"},
            "response":{"resultKind":"image","resultPaths":["data.0.url"]}}]}
    })
}
fn zip(manifest: Value, files: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    zip.start_file("manifest.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    for (path, data) in files {
        zip.start_file(*path, SimpleFileOptions::default()).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn tgz(meta: Value, files: &[(&str, &str)]) -> Vec<u8> {
    let enc = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
    let mut archive = tar::Builder::new(enc);
    let mut put = |path: &str, data: &str| {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, format!("package/{path}"), data.as_bytes())
            .unwrap();
    };
    put("package.json", &meta.to_string());
    for (path, data) in files {
        put(path, data);
    }
    archive.into_inner().unwrap().finish().unwrap()
}

#[tokio::test]
async fn zip_status_aliases_and_old_disabled_settings_survive_restart() {
    let db = new_db().await;
    repo::put_system_setting(
        db.pool(),
        repo_plugins::LEGACY_DISABLED,
        r#"["openai-images"]"#,
        "admin",
    )
    .await
    .unwrap();
    let (router, registry) = app(&db, "").await;
    assert!(
        repo::get_system_setting(db.pool(), repo_plugins::LEGACY_DISABLED)
            .await
            .unwrap()
            .is_none()
    );
    assert!(registry.get("openai-image").is_none());
    let admin = register(&router, "plugadmin").await;
    let member = register(&router, "plugmember").await;
    let raw_manifest = manifest("images-package", "media-protocol");
    let blob = zip(raw_manifest.clone(), &[]);
    assert_eq!(
        upload(&router, &member, &blob, "").await.0,
        StatusCode::FORBIDDEN
    );
    let (code, r) = upload(&router, &admin, &blob, "media.beeftv-plugin").await;
    assert_eq!(code, StatusCode::OK, "{r}");
    assert_eq!(r["data"]["plugin"]["status"], "enabled");
    assert_eq!(
        registry.get("old-media").unwrap().manifest.id,
        "media-protocol"
    );
    let (code, _, data) = raw(
        &router,
        Request::get("/api/plugins/images-package/package")
            .header("authorization", format!("Bearer {admin}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(data, blob);
    let catalog = get(
        &router,
        "/api/plugins/catalog?scope=user.custom-channel&capability=image",
        &member,
    )
    .await;
    assert!(
        catalog["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "media-protocol" && p["aliases"][0] == "old-media")
    );
    for other in [
        zip(manifest("duplicate", "media-protocol"), &[]),
        zip(raw_manifest.clone(), &[("../bad.js", "no")]),
        zip(manifest("media-conversion", "clash"), &[]),
    ] {
        assert!(!upload(&router, &admin, &other, "").await.0.is_success());
        assert!(registry.get("media-protocol").is_some());
    }
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/images-package/disable",
            &member,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (code, v) = request(
        &router,
        Method::POST,
        "/api/plugins/images-package/disable",
        &admin,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["state"]["effectiveEnabled"], false);
    assert!(registry.get("old-media").is_none());
    assert!(registry.get("media-protocol").is_none());
    blocked_task(&db, &router, &admin, "old-media").await;
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/protocols/test",
            &admin,
            Some(json!({"pluginId":"old-media"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (router, registry) = app(&db, "").await;
    assert!(registry.get("old-media").is_none());
    assert!(registry.get("openai-image").is_none());
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/images-package/enable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(registry.get("old-media").is_some());
    let (_, reported) = request(
        &router,
        Method::POST,
        "/api/plugins/images-package/load-error",
        &admin,
        Some(json!({"error":"activation failed"})),
    )
    .await;
    assert_eq!(reported["data"]["plugin"]["error"], "activation failed");
    assert!(registry.get("media-protocol").is_none());
    let (router2, reg2) = app(&db, "").await;
    assert!(reg2.get("media-protocol").is_none());
    assert_eq!(
        get(&router2, "/api/plugins/status", &admin).await["states"]["images-package"]["effectiveEnabled"],
        false
    );
    assert_eq!(
        request(
            &router2,
            Method::DELETE,
            "/api/plugins/images-package",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &router2,
            Method::POST,
            "/api/plugins/images-package/enable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert!(
        !repo_plugins::platform(db.pool())
            .await
            .unwrap()
            .contains_key("images-package")
    );
}

#[tokio::test]
async fn application_files_user_activation_load_error_and_skills_are_isolated() {
    let db = new_db().await;
    let (router, registry) = app(&db, "").await;
    let admin = register(&router, "centeradmin").await;
    let user = register(&router, "centeruser").await;
    let member = register(&router, "centertwo").await;
    let meta = json!({"name":"@test/web","version":"1.0.0","pi":{"skills":["./skills"]},
        "beeftv":{"name":"网页包","client":"./client/index.js","contributes":{"providers":[{
            "id":"local-node","module":"./provider.mjs","label":"Node","scopes":["user.custom-channel"],"capabilities":["image"]}]}}});
    let js = "import './helper.js'; export function activate(host){}";
    let blob = tgz(
        meta.clone(),
        &[
            ("client/index.js", js),
            ("client/helper.js", "export const name=1;"),
            ("client/style.css", "*{}"),
            ("provider.mjs", "throw new Error('never execute')"),
            (
                "skills/plugin/SKILL.md",
                "---\nname: test\ndescription: test plugin\n---\nhello\n",
            ),
        ],
    );
    let (code, r) = upload(&router, &admin, &blob, "web.tgz").await;
    assert_eq!(code, StatusCode::OK, "{r}");
    assert_eq!(r["data"]["plugin"]["manifest"]["id"], "test-web");
    download_matches(
        &router,
        &admin,
        "test-web",
        &blob,
        &r["data"]["plugin"]["sha256"],
    )
    .await;
    blocked_task(&db, &router, &admin, "local-node").await;
    assert!(
        registry
            .blocked_reason("local-node")
            .unwrap()
            .contains("Node")
    );
    assert!(registry.get("local-node").is_none());
    assert_eq!(registry.skill_packages()[0].id, "test-web");
    let enabled = get(&router, "/api/plugins/packages/enabled", &user).await;
    assert_eq!(enabled["packages"][0]["client"], "./client/index.js");
    assert!(!enabled.to_string().contains("beeftv-plugins-"));
    let path = "/api/plugins/test-web/files/client/index.js?v=1";
    let (status, headers, bytes) = raw(
        &router,
        Request::get(path)
            .header("cookie", format!("dxtv_team_session={user}"))
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(bytes, js.as_bytes());
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .contains("javascript")
    );
    for p in ["client/helper.js", "client/style.css"] {
        let (status, _, _) = raw(
            &router,
            Request::get(format!("/api/plugins/test-web/files/{p}"))
                .header("authorization", format!("Bearer {user}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    for p in [
        "%2e%2e/private.js",
        "node_modules/bad.js",
        ".git/config.js",
        "%5Cpath.js",
        "client/index.exe",
    ] {
        let (status, _, _) = raw(
            &router,
            Request::get(format!("/api/plugins/test-web/files/{p}"))
                .header("authorization", format!("Bearer {user}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert!(!status.is_success(), "{p}");
    }
    let (status, r) = request(
        &router,
        Method::POST,
        "/api/plugins/test-web/load-error",
        &user,
        Some(json!({"error":"load failed https://private.example/?token=PRIVATE_TEST"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert!(!r.to_string().contains("PRIVATE_TEST"));
    let status_path = "/api/plugins/status";
    assert_eq!(
        get(&router, status_path, &user).await["states"]["test-web"]["effectiveEnabled"],
        false
    );
    assert_eq!(
        get(&router, status_path, &member).await["states"]["test-web"]["effectiveEnabled"],
        true
    );
    assert_eq!(
        request(
            &router,
            Method::PUT,
            "/api/plugins/test-web/activation",
            &user,
            Some(json!({"enabled":true}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let activation = "/api/plugins/prompt-optimizer/activation";
    assert_eq!(
        request(
            &router,
            Method::PUT,
            activation,
            &user,
            Some(json!({"enabled":true}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        get(&router, status_path, &member).await["states"]["prompt-optimizer"]["effectiveEnabled"],
        false
    );
    let (code, _) = request(
        &router,
        Method::POST,
        "/api/plugins/test-web/disable",
        &admin,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert!(registry.skill_packages().is_empty());
    assert_eq!(
        request(&router, Method::GET, path, &member, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (router, registry) = app(&db, "").await;
    assert_eq!(
        get(&router, status_path, &user).await["states"]["prompt-optimizer"]["effectiveEnabled"],
        true
    );
    assert!(registry.skill_packages().is_empty());
    let (code, r) = upload(
        &router,
        &admin,
        &tgz(meta, &[("client/index.js", "invalid")]),
        "bad.tgz",
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{r}");
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/test-web/enable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(registry.skill_packages()[0].id, "test-web");
    assert_eq!(
        request(
            &router,
            Method::DELETE,
            "/api/plugins/test-web",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(registry.skill_packages().is_empty());
}

#[tokio::test]
async fn shipped_package_catalog_uses_actual_multi_provider_mappings_and_market_files() {
    let db = new_db().await;
    let (router, registry) = app(&db, "../../../plugin-packages").await;
    let admin = register(&router, "builtinadmin").await;
    let user = register(&router, "builtinuser").await;
    assert!(registry.list_manifests().len() > 50);
    assert!(registry.get("ll2-vidu-video").is_some());
    let (status, _, bytes) = raw(
        &router,
        Request::get("/api/plugins/beeftv-plugin-market/files/client/index.js")
            .header("authorization", format!("Bearer {user}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(bytes.len() > 1000);
    let cached = get(&router, "/api/plugins/market/curated?cached=1", &admin).await;
    assert!(
        cached["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "beeftv-plugin-character-replacement")
    );
    let (_, r) = request(
        &router,
        Method::POST,
        "/api/plugins/beeftv-plugin-ll2/disable",
        &admin,
        None,
    )
    .await;
    assert_eq!(r["code"], 0, "{r}");
    assert!(registry.get("ll2-vidu-video").is_none());
    assert!(registry.get("ll2-seedance-video").is_none());
    assert!(registry.get("openai-image").is_some());
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/openai-images/disable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(registry.get("openai-image").is_none());
    assert!(registry.get("openai-images").is_none());
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/openai-chat-completions/disable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    for alias in [
        "openai",
        "chat",
        "chat-completion",
        "chat-completions",
        "openai-chat-completions",
        "chat.completions",
    ] {
        assert!(registry.blocked_reason(alias).is_some(), "{alias}");
    }
}
