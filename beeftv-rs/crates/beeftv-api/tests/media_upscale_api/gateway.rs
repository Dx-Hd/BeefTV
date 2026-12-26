use super::*;
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Gateway {
    base: String,
    image: bool,
    artifact: Vec<u8>,
    upload: Value,
    estimates: usize,
    uploads: usize,
    posts: Vec<String>,
    downloads: usize,
    cancelled: bool,
}

async fn respond(
    State(state): State<Arc<Mutex<Gateway>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut g = state.lock().unwrap();
    let k = if g.image { "image" } else { "video" };
    let model = if g.image {
        "topaz-standard-v2"
    } else {
        "topaz-proteus"
    };
    let path = uri.path();
    if path.starts_with("/v1/") {
        assert_eq!(
            headers["authorization"],
            "Bearer personal-credential-fixture"
        );
        if path.starts_with("/v1/media-upscale/") {
            assert!(!headers.contains_key("x-beefapi-media-protocol"));
        } else {
            assert_eq!(headers["x-beefapi-media-protocol"], "managed-media-v1");
        }
    } else {
        assert!(!headers.contains_key("authorization"));
    }
    let v = if method == Method::POST {
        serde_json::from_slice::<Value>(&body).unwrap()
    } else {
        Value::Null
    };
    match (method, path) {
        (Method::GET, "/v1/models") => {
            let types = if g.image {
                json!(["image", "upscale"])
            } else {
                json!(["image", "video"])
            };
            ([("x-beefapi-media-protocol","managed-media-v1")],Json(json!({"media_protocol":{
                "version":"managed-media-v1","task_submit_url":"/v1/media/tasks","task_query_url_template":"/v1/media/tasks/{task_ref}",
                "uploads_url":"/v1/media/uploads","supported_media_types":types
            }}))).into_response()
        }
        (Method::POST, "/v1/media/uploads") => {
            g.uploads += 1;
            assert_eq!(v["kind"], k);
            g.upload = v;
            Json(json!({"upload_url":format!("{}/upload",g.base),"upload_method":"PUT","ticket":"local"})).into_response()
        }
        (Method::PUT, "/upload") => {
            assert_eq!(g.upload["bytes"], body.len());
            assert_eq!(g.upload["sha256"], hex::encode(Sha256::digest(&body)));
            StatusCode::OK.into_response()
        }
        (Method::POST, "/v1/media/uploads/complete") => {
            assert_eq!(v["ticket"], "local");
            Json(json!({"url":format!("{}/source",g.base),"kind":k,"bytes":g.upload["bytes"],"sha256":g.upload["sha256"]})).into_response()
        }
        (Method::POST, "/v1/media-upscale/estimate") => {
            assert_eq!(v["model"], model);
            assert_eq!(v[format!("{k}_url")], format!("{}/source", g.base));
            if g.image {
                assert_eq!(v["face_enhancement"], false);
                assert_eq!(v["output_format"], "png");
            } else {
                assert_eq!(v["H264_output"], true);
            }
            let factor = v["upscale_factor"].as_i64().unwrap();
            g.estimates += 1;
            Json(json!({"model":if factor==3{"wrong"}else{model},"reservation":if factor==1{0.}else{1.75},
                "currency":"CNY","generation_submitted":factor==4})).into_response()
        }
        (Method::POST, "/v1/media/tasks") if g.image => {
            let id = headers["idempotency-key"].to_str().unwrap();
            assert_eq!(v["task_ref"], id);
            assert_eq!(v["operation"], "upscale");
            assert_eq!(v["media_type"], "upscale");
            assert_eq!(v["model"], model);
            assert_eq!(v["options"]["upscale_factor"], 2);
            assert_eq!(v["options"]["output_format"], "png");
            assert_eq!(v["input"]["references"][0]["kind"], k);
            assert_eq!(v["input"]["references"][0]["role"], "source");
            assert_eq!(
                v["input"]["references"][0]["url"],
                format!("{}/source", g.base)
            );
            assert!(!g.posts.iter().any(|v| v == id));
            g.posts.push(id.to_owned());
            if g.posts.len() == 1 {
                return StatusCode::BAD_GATEWAY.into_response();
            }
            Json(json!({"task_ref":g.posts[0],"media_type":"upscale","model":model,"status":"completed",
                "outputs":[{"kind":k,"url":format!("{}/result",g.base)}]})).into_response()
        }
        (Method::GET, p) if g.image && p.starts_with("/v1/media/tasks/") => {
            let id = p.strip_prefix("/v1/media/tasks/").unwrap();
            assert!(g.posts.iter().any(|task| task == id));
            Json(json!({"task_ref":id,"media_type":"upscale","model":model,"status":"completed","billing_state":"settled",
                "outputs":[{"kind":k,"url":format!("{}/result",g.base)}]})).into_response()
        }
        (Method::GET, "/result") if g.image => {
            g.downloads += 1;
            let content = if g.downloads == 1 {
                b"invalid image".to_vec()
            } else {
                g.artifact.clone()
            };
            ([("content-type", "image/png")], content).into_response()
        }
        (Method::POST, "/v1/media-upscale/tasks") if !g.image => {
            let id = headers["idempotency-key"].to_str().unwrap().to_owned();
            assert!(!id.is_empty() && !g.posts.contains(&id));
            assert_eq!(v["video_url"], format!("{}/source", g.base));
            assert_eq!(v["model"], model);
            assert_eq!(v["upscale_factor"], 2);
            assert_eq!(v["H264_output"], true);
            g.posts.push(id);
            Json(json!({"task_id":format!("original-{}",g.posts.len())})).into_response()
        }
        (Method::GET, "/v1/media-upscale/tasks/original-1/content") if !g.image => {
            g.downloads += 1;
            ([("content-type", "video/mp4")], g.artifact.clone()).into_response()
        }
        (Method::POST, "/v1/media-upscale/tasks/original-2/cancel") if !g.image => {
            assert!(!g.cancelled);
            g.cancelled = true;
            Json(json!({"task_id":"original-2","cancellation_requested":true})).into_response()
        }
        (Method::GET, p) if !g.image && p.starts_with("/v1/media-upscale/tasks/") => {
            let id = p.rsplit('/').next().unwrap();
            let status = match id {
                "original-1" => "completed",
                "original-2" if g.cancelled => "cancelled",
                "original-2" => "in_progress",
                _ => panic!("错误原单 {id}"),
            };
            Json(
                json!({"task_id":id,"model":model,"media_type":k,"status":status,
                "url":format!("{}/not-the-result",g.base)}),
            )
            .into_response()
        }
        (method, _) => panic!("不应有请求 {method} {path}"),
    }
}

pub(super) async fn run(kind: &str) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let dir = std::env::temp_dir().join(format!("upscale-fixture-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let artifact = if kind == "image" {
        image(8, 6)
    } else {
        video(&dir, false).await
    };
    let state = Arc::new(Mutex::new(Gateway {
        base: base.clone(),
        image: kind == "image",
        artifact,
        ..Default::default()
    }));
    let mock = Router::new().fallback(respond).with_state(state.clone());
    let handle = tokio::spawn(async move { axum::serve(socket, mock).await.unwrap() });
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "official_upscale", "--nocapture"])
        .env(FLAG, kind)
        .env("BEEFTV_ENTERPRISE_TEST_ORIGIN", &base)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .env("TEMP", &dir)
        .env("TMP", &dir)
        .env("TMPDIR", &dir)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    handle.abort();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(status.success());
    let state = state.lock().unwrap();
    if kind == "image" {
        assert_eq!(
            (
                state.estimates,
                state.uploads,
                state.posts.len(),
                state.downloads
            ),
            (5, 7, 2, 3)
        );
    } else {
        assert_eq!(
            (
                state.estimates,
                state.uploads,
                state.posts.len(),
                state.downloads
            ),
            (1, 3, 2, 1)
        );
        assert!(state.cancelled);
    }
}
