use super::*;
use axum::{Json, extract::Path as Params, routing::get as route};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const ID: &str = "beeftv-plugin-fixture";

fn package(version: &str) -> Vec<u8> {
    tgz(
        json!({"name":ID,"version":version,"beeftv":{"name":"网页包","client":"./app.js"}}),
        &[("app.js", &format!("export const version='{version}'"))],
    )
}

async fn fixture_request(root: &str) {
    let db = new_db().await;
    let (router, _) = app(&db, "").await;
    let admin = register(&router, "marketadmin").await;
    let packages = get(&router, "/api/plugins/market/search?q=fixture", &admin).await;
    assert_eq!(packages["items"][0]["id"], ID);
    let source = json!({"source":format!("{ID}@1.0.0")});
    let (code, v) = request(
        &router,
        Method::POST,
        "/api/plugins/install",
        &admin,
        Some(source),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let before = v["data"]["plugin"]["manifest"]["revision"].clone();
    assert_eq!(v["data"]["plugin"]["manifest"]["version"], "1.0.0");
    assert_eq!(v["data"]["plugin"]["updateSource"], "registry");
    let changes = get(&router, "/api/plugins/updates", &admin).await;
    assert_eq!(changes["updates"][0]["latest"], "1.1.0");
    assert_eq!(changes["upToDate"], json!([]));
    let update = format!("/api/plugins/{ID}/update");
    let (code, stale) = request(
        &router,
        Method::POST,
        &update,
        &admin,
        Some(json!({"expectedRevision":"stale"})),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(stale["reason"], "plugin_update_conflict");
    let (code, e) = request(
        &router,
        Method::POST,
        &update,
        &admin,
        Some(json!({"expectedRevision":before})),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{e}");
    assert_eq!(e["reason"], "plugin_integrity_failed");
    let path = format!("/api/plugins/{ID}/files/app.js");
    let versioned_url = format!(
        "/api/plugins/{ID}/files/_v/{}.0/app.js",
        before.as_str().unwrap()
    );
    let read_revision = || {
        Request::get(&versioned_url)
            .header("authorization", format!("Bearer {admin}"))
            .body(Body::empty())
            .unwrap()
    };
    let (status, _, bytes) = raw(&router, read_revision()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"export const version='1.0.0'");
    let (status, _, bytes) = raw(
        &router,
        Request::get(&path)
            .header("authorization", format!("Bearer {admin}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"export const version='1.0.0'");
    let (code, v) = request(&router, Method::POST, &update, &admin, Some(json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_ne!(before, v["data"]["plugin"]["manifest"]["revision"]);
    assert_eq!(raw(&router, read_revision()).await.0, StatusCode::CONFLICT);
    assert_eq!(v["data"]["plugin"]["manifest"]["versionedFiles"], true);
    assert_eq!(v["data"]["plugin"]["manifest"]["version"], "1.1.0");
    download_matches(
        &router,
        &admin,
        ID,
        &package("1.1.0"),
        &v["data"]["plugin"]["sha256"],
    )
    .await;
    let (code, late) = request(
        &router,
        Method::POST,
        &format!("/api/plugins/{ID}/load-error"),
        &admin,
        Some(json!({"revision":before,"error":"old activation failed"})),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{late}");
    assert_eq!(late["reason"], "plugin_revision_conflict");
    let changes = get(&router, "/api/plugins/updates", &admin).await;
    assert_eq!(changes["updates"], json!([]));
    assert_eq!(changes["upToDate"], json!([ID]));
    let (_, _, bytes) = raw(
        &router,
        Request::get(&path)
            .header("authorization", format!("Bearer {admin}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(bytes, b"export const version='1.1.0'");
    for q in [
        json!({"source":ID,"registry":"http://127.0.0.1:1"}),
        json!({"source":format!("{root}/archive.tgz?token=private")}),
        json!({"source":"https://localhost/other"}),
        json!({"source":"/etc"}),
    ] {
        let (code, r) = request(
            &router,
            Method::POST,
            "/api/plugins/install",
            &admin,
            Some(q),
        )
        .await;
        assert!(code.is_client_error(), "{r}");
    }
}

#[tokio::test]
async fn real_market_fetch_integrity_failure_rollback_and_upgrade() {
    if std::env::var("BEEFTV_PLUGIN_MARKET_FIXTURE_CHILD").as_deref() == Ok("yes") {
        let root = std::env::var("CANVAS_PLUGIN_NPM_REGISTRY").unwrap();
        let addr: std::net::SocketAddr = root.strip_prefix("http://").unwrap().parse().unwrap();
        assert!(addr.ip().is_loopback() && addr.port() != 0);
        assert_eq!(
            std::env::var("CANVAS_PLUGIN_CURATED_URL").unwrap(),
            format!("{root}/registry.json")
        );
        fixture_request(&root).await;
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let fail = Arc::new(AtomicBool::new(true));
    let server=Router::new()
        .route("/registry.json",route(||async{Json(json!({"plugins":[]}))}))
        .route("/-/v1/search",route(||async{Json(json!({"objects":[{"package":{"name":ID,"version":"1.1.0","keywords":["beeftv-plugin"]}}]}))}))
        .route("/beeftv-plugin-fixture/{version}",route({
            let root=root.clone();
            move|Params(version):Params<String>|async move{
                let v=if version=="latest"{"1.1.0"}else{&version};
                let digest=STANDARD.encode(Sha512::digest(package(v)));
                Json(json!({"name":ID,"version":v,"dist":{"tarball":format!("{root}/blob/{v}"),"integrity":format!("sha512-{digest}")}}))
            }
        }))
        .route("/blob/{version}",route(move|Params(v):Params<String>|async move{
            if v=="1.1.0" && fail.swap(false,Ordering::SeqCst){return b"broken".to_vec();}
            package(&v)
        }));
    let handle = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    // 环境只存在于这个测试子进程，其他并行用例不能访问该服务。
    let result = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "market::real_market_fetch_integrity_failure_rollback_and_upgrade",
            "--nocapture",
        ])
        .env("BEEFTV_PLUGIN_MARKET_FIXTURE_CHILD", "yes")
        .env("CANVAS_PLUGIN_NPM_REGISTRY", &root)
        .env("CANVAS_PLUGIN_CURATED_URL", format!("{root}/registry.json"))
        .output()
        .await
        .unwrap();
    handle.abort();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
