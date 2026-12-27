use super::*;
#[path = "../support/fixtures.rs"]
mod samples;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[derive(Default)]
struct Gateway {
    base: String,
    phase: String,
    discoveries: u32,
    uploads: Vec<Value>,
    received: Vec<usize>,
    resumes: u8,
    completed: Vec<usize>,
    posts: HashMap<String, String>,
    polls: Vec<String>,
    first_downloads: u32,
    second_downloads: u32,
    legacy: Vec<String>,
}
fn discovery(legacy: bool) -> Value {
    let types = if legacy {
        json!(["image"])
    } else {
        json!(["image", "video", "audio"])
    };
    json!({"media_protocol":{"version":"managed-media-v1","supported_media_types":types,
        "task_submit_url":"/v1/media/tasks","task_query_url_template":"/v1/media/tasks/{task_ref}",
        "uploads_url":"/v1/media/uploads"},
        "data":[{"id":"still","image_capabilities":{"size":{"parameter":"size","values":["1024x1024","1280x720"],"allowCustom":false},
           "quality":{"supported":false}}},
           {"id":"motion","video_capabilities":{"resolutions":["480p","2k","4K"]}},
           {"id":"voice","media_capabilities_version":"audio-v1",
             "media_capabilities":{"audio":{"operations":["synthesize"],"options":["voice","speed","instructions"],
               "reference_kinds":["image"],"max_outputs":1}}}]})
}
fn artifact(ty: &'static str, data: Vec<u8>) -> Response {
    ([("content-type", ty)], data).into_response()
}
fn sound() -> Response {
    artifact("audio/mpeg", samples::mp3())
}

#[tokio::test]
async fn cancelling_a_legacy_video_releases_the_worker_while_waiting_for_content_headers() {
    use axum::routing::{get, post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let waiting = Arc::new(tokio::sync::Notify::new());
    let signal = waiting.clone();
    let submissions = Arc::new(AtomicUsize::new(0));
    let counter = submissions.clone();
    let mock = Router::new()
        .route(
            "/waiting",
            get(move || async move { waiting.notified().await }),
        )
        .route(
            "/v1/models",
            get(|| async {
                (
                    [("x-beefapi-media-protocol", "managed-media-v1")],
                    Json(discovery(true)),
                )
            }),
        )
        .route(
            "/v1/videos",
            post(move || {
                let index = counter.fetch_add(1, Ordering::SeqCst);
                async move { Json(json!({"id":format!("delivery-{index}")})) }
            }),
        )
        .route(
            "/v1/videos/{id}",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    Json(json!({"id":id,"status":"completed"}))
                },
            ),
        )
        .route(
            "/v1/videos/{id}/content",
            get(
                move |axum::extract::Path(id): axum::extract::Path<String>,
                      headers: axum::http::HeaderMap| {
                    let waiting = signal.clone();
                    async move {
                        assert_eq!(headers["x-beeftv-video-delivery"], "direct");
                        assert_eq!(headers["authorization"], format!("Bearer {KEY}"));
                        if id == "delivery-0" {
                            waiting.notify_one();
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        artifact("video/mp4", samples::mp4())
                    }
                },
            ),
        );
    let handle = tokio::spawn(async move { axum::serve(socket, mock).await.unwrap() });
    let dir = Temp(std::env::temp_dir().join(format!("official-media-{}", Uuid::new_v4())));
    std::fs::create_dir(&dir.0).unwrap();
    child(&dir, &base, "content-headers").await;
    assert_eq!(submissions.load(Ordering::SeqCst), 2);
    handle.abort();
}

pub(super) async fn cancel_legacy_video(f: &Fixture) {
    let base = std::env::var("BEEFTV_ENTERPRISE_TEST_ORIGIN").unwrap();
    assert!(base.starts_with("http://127.0.0.1:"));
    let mut video = media("video", "waiting-delivery");
    video["input"]["config"]["videoSeconds"] = json!("8");
    let id = f.submit(video).await;
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap()
        .get(format!("{base}/waiting"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    f.call(&format!("/api/tasks/{id}/cancel"), Some(json!({})), 200)
        .await;
    let mut next = media("video", "next-delivery");
    next["input"]["config"]["videoSeconds"] = json!("8");
    let second = f.submit(next).await;
    tokio::time::timeout(Duration::from_secs(6), f.success(&second))
        .await
        .expect("cancelled response kept the only worker");
    assert_eq!(f.wait(&id, "terminal").await["status"], "cancelled");
    let rows = repo::list_resources(f.db.pool(), &f.workspace, None, 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
}

async fn respond(State(server): State<Arc<Mutex<Gateway>>>, req: Request<Body>) -> Response {
    let (r, body) = req.into_parts();
    let bytes = to_bytes(body, 4 << 20).await.unwrap();
    let path = r.uri.path();
    let header = |key: &str| {
        r.headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    let body: Value = if r.method == Method::POST {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        Value::Null
    };
    assert!(!body.to_string().contains(KEY));
    assert!(!body.to_string().contains("resource:"));
    let mut g = server.lock().unwrap();
    let base = g.base.clone();
    let legacy = g.phase == "legacy";
    let official = path.starts_with("/v1/");
    assert_eq!(
        header("authorization") == format!("Bearer {KEY}"),
        official,
        "{path}"
    );
    if !official {
        assert!(header("authorization").is_empty());
    }
    let protocol = "x-beefapi-media-protocol";
    if path == "/v1/models" || path.starts_with("/v1/media/") {
        assert_eq!(header(protocol), "managed-media-v1");
    } else {
        assert_eq!(header(protocol), "");
    }
    match (r.method.as_str(), path) {
        ("GET", "/v1/models") => {
            g.discoveries += 1;
            if g.phase == "rejected" {
                return match g.discoveries {
                    8 => Json(json!({"data":[{"id":"motion"}]})).into_response(),
                    9 => {
                        let mut bad = discovery(true);
                        bad["media_protocol"]["uploads_url"] = json!("/unexpected");
                        ([(protocol, "managed-media-v1")], Json(bad)).into_response()
                    }
                    _ => StatusCode::BAD_GATEWAY.into_response(),
                };
            }
            ([(protocol, "managed-media-v1")], Json(discovery(legacy))).into_response()
        }
        ("POST", "/v1/media/uploads") => {
            assert_eq!(body["resumable"], true);
            assert_eq!(body["kind"], "image");
            assert_eq!(body["mime"], "image/png");
            let idx = g.uploads.len();
            let expected = image([5, 6, 6, 5][idx]);
            assert_eq!(body["sha256"], format!("{:x}", Sha256::digest(&expected)));
            assert_eq!(body["bytes"], expected.len());
            g.uploads.push(body);
            let url = format!("{base}/storage/{idx}");
            let mut res = json!({"ticket":idx.to_string(),"upload_method":"PUT"});
            if idx == 1 {
                let prior = expected.len() - 3;
                res["multipart"] = json!({"part_bytes":prior,"parts":[{"number":1,"bytes":prior,"received":true},
                 {"number":2,"bytes":3,"upload_url":url,"required_headers":{"x-test-upload":"part",
                    "authorization":"not-for-storage","x-api-key":"not-for-storage","x-canvas-upstream":"hidden"}}]});
            } else {
                res["upload_url"] = json!(url);
            }
            Json(res).into_response()
        }
        ("PUT", path) if path.starts_with("/storage/") => {
            let idx: usize = path.rsplit('/').next().unwrap().parse().unwrap();
            let expected = image([5, 6, 6, 5][idx]);
            if idx == 1 {
                assert_eq!(header("x-test-upload"), "part");
                assert_eq!(header("x-api-key"), "");
                assert_eq!(header("x-canvas-upstream"), "");
            }
            assert_eq!(
                &bytes[..],
                &expected[if idx == 1 { expected.len() - 3 } else { 0 }..]
            );
            g.received.push(idx);
            if idx < 2 {
                StatusCode::BAD_GATEWAY.into_response()
            } else {
                StatusCode::NO_CONTENT.into_response()
            }
        }
        ("POST", "/v1/media/uploads/resume") => {
            assert_eq!(body["ticket"], "1");
            assert_eq!(g.received, [0, 1]);
            g.resumes += 1;
            let prior = image(6).len() - 3;
            Json(json!({"ticket":"1","multipart":{"part_bytes":prior,"parts":[{"number":1,"bytes":prior,"received":true},
                    {"number":2,"bytes":3,"received":true}]}})).into_response()
        }
        ("POST", "/v1/media/uploads/complete") => {
            let idx: usize = body["ticket"].as_str().unwrap().parse().unwrap();
            assert_eq!(g.received.last(), Some(&idx));
            g.completed.push(idx);
            let mut result = g.uploads[idx].clone();
            result["url"] = json!(format!("{base}/reference/{idx}"));
            Json(result).into_response()
        }
        ("POST", "/v1/media/tasks") => {
            let id = body["task_ref"].as_str().unwrap();
            let kind = body["media_type"].as_str().unwrap();
            assert_eq!(header("idempotency-key"), id);
            assert!(
                g.posts.insert(id.to_owned(), kind.to_owned()).is_none(),
                "重复提交原单"
            );
            let refs = &body["input"]["references"];
            let reference = |idx: u8, role: &str| json!({"kind":"image","url":format!("{base}/reference/{idx}"),"role":role});
            match kind {
                "image" => {
                    assert_eq!(g.phase, "start");
                    assert_eq!(body["model"], "still");
                    assert_eq!(body["operation"], "edit");
                    assert_eq!(body["input"]["prompt"], "system\n\npicture-edit");
                    assert_eq!(
                        *refs,
                        json!([reference(0, "reference"), reference(1, "mask")])
                    );
                    assert_eq!(body["options"]["size"], "1280x720");
                    assert_eq!(body["options"]["n"], 2);
                    assert!(body["options"].get("quality").is_none());
                    Json(json!({"task_ref":id,"task_id":"image-job","media_type":kind,"status":"queued",
                   "usage_state":"pending","billing_state":"reserved"})).into_response()
                }
                "video" => {
                    assert_eq!(body["operation"], "image_to_video");
                    assert_eq!(
                        *refs,
                        json!([
                            reference(2, "first_frame"),
                            reference(2, "last_frame"),
                            reference(3, "reference")
                        ])
                    );
                    assert_eq!(body["options"]["seconds"].as_f64(), Some(6.0));
                    assert_eq!(body["options"]["resolution"], "4K");
                    // 上游受理后应答丢失，必须按本地 task_ref 取回。
                    StatusCode::BAD_GATEWAY.into_response()
                }
                "audio" => {
                    assert_eq!(body["operation"], "synthesize");
                    assert_eq!(body["options"], json!({"voice":"speaker","speed":1.25}));
                    Json(json!({"task_ref":id,"media_type":kind,"status":"completed","billing_state":"pending",
                   "outputs":[{"kind":"audio","url":format!("{base}/not-yet")}]})).into_response()
                }
                _ => unreachable!(),
            }
        }
        ("GET", path) if path.starts_with("/v1/media/tasks/") => {
            let id = path.rsplit('/').next().unwrap();
            let kind = g.posts.get(id).unwrap().clone();
            assert_eq!(r.uri.query().unwrap(), format!("media_type={kind}"));
            if g.phase == "start" {
                return Json(json!({"task_ref":id,"task_id":"image-job","media_type":kind,"status":"queued"})).into_response();
            }
            assert_eq!(g.phase, "collect");
            g.polls.push(kind.clone());
            let mut result = json!({"task_ref":id,"media_type":kind,"status":"completed",
             "usage_state":"completed","billing_state":"settled","reconcile_deadline":1900000000,
             "charged_quota":7,"usage":{"total_tokens":42,"raw":"fixture-private-link"},
             "outputs":[{"kind":kind,"url":format!("{base}/artifact/{kind}?sig=fixture-private-link")}]});
            if kind == "image" {
                result["task_id"] = json!("image-job");
                result["outputs"][0]["metadata"] = json!({"name":"foreground","layer_index":0,"bounds":{"width":10},"raw":"fixture-private-link"});
                result["outputs"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"kind":"image","url":format!("{base}/artifact/second")}));
            }
            if kind == "audio" && g.polls.iter().filter(|p| p.as_str() == "audio").count() == 1 {
                result.as_object_mut().unwrap().remove("billing_state");
                result["outputs"][0]["url"] = json!(format!("{base}/not-yet"));
            }
            Json(result).into_response()
        }
        ("GET", "/artifact/image") => {
            g.first_downloads += 1;
            artifact("image/png", image(7))
        }
        ("GET", "/artifact/second") => {
            g.second_downloads += 1;
            if g.second_downloads == 1 {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                artifact("image/png", image(8))
            }
        }
        ("GET", "/artifact/video") => artifact("video/mp4", samples::mp4()),
        ("GET", "/artifact/audio") => sound(),
        ("POST", "/v1/videos") if legacy => {
            assert!(!header("idempotency-key").is_empty());
            assert_eq!(body["seconds"], "8");
            g.legacy.push("video".into());
            Json(json!({"id":"original-video"})).into_response()
        }
        ("GET", "/v1/videos/original-video") if legacy => {
            assert_eq!(header("x-beeftv-video-delivery"), "direct");
            g.legacy.push("poll".into());
            Json(json!({"id":"original-video","status":"completed","video_url":format!("{base}/artifact/video")})).into_response()
        }
        ("POST", "/v1/audio/speech") if legacy => {
            assert!(!header("idempotency-key").is_empty());
            if body["input"] == "legacy-stream" {
                assert!(body.get("voice").is_none());
                g.legacy.push("stream".into());
                return artifact("text/event-stream",format!("data: {{\"type\":\"speech.audio.delta\",\"audio\":\"{}\"}}\r\n\r\ndata: {{\"type\":\"speech.audio.done\"}}\n\n",samples::AUDIO).into_bytes());
            }
            if body["input"] == "legacy-error" {
                g.legacy.push("bad".into());
                return artifact(
                    "audio/mpeg",
                    br#"{"error":"fixture-private-link"}"#.to_vec(),
                );
            }
            assert_eq!(body["voice"], "speaker");
            assert_eq!(body["input"], "legacy-speech");
            g.legacy.push("audio".into());
            sound()
        }
        _ => panic!("错误请求 {} {path}", r.method),
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
pub(super) async fn run() {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let dir = Temp(std::env::temp_dir().join(format!("official-media-{}", Uuid::new_v4())));
    std::fs::create_dir(&dir.0).unwrap();
    let state = Arc::new(Mutex::new(Gateway {
        base: base.clone(),
        ..Default::default()
    }));
    let mock = Router::new().fallback(respond).with_state(state.clone());
    let handle = tokio::spawn(async move { axum::serve(socket, mock).await.unwrap() });
    for phase in ["start", "collect", "legacy", "rejected"] {
        state.lock().unwrap().phase = phase.to_owned();
        child(&dir, &base, phase).await;
    }
    handle.abort();
    let g = state.lock().unwrap();
    assert_eq!(g.discoveries, 10);
    assert_eq!(g.posts.len(), 3);
    assert_eq!(g.completed, [0, 1, 2, 3]);
    assert_eq!(g.received, [0, 1, 2, 3]);
    assert_eq!(g.resumes, 1);
    assert_eq!(g.polls, ["image", "image", "video", "audio", "audio"]);
    assert_eq!((g.first_downloads, g.second_downloads), (1, 2));
    assert_eq!(g.legacy, ["video", "poll", "audio", "stream", "bad"]);
}

async fn child(dir: &Temp, base: &str, phase: &str) {
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "official_media", "--nocapture"])
        .env(FLAG, phase)
        .env("BEEFTV_ENTERPRISE_TEST_ORIGIN", base)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .env("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
        .env("CANVAS_MEDIA_DOWNLOAD_CONCURRENCY", "1")
        .env("TEMP", &dir.0)
        .env("TMP", &dir.0)
        .env("TMPDIR", &dir.0)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    assert!(status.success(), "{phase} 子进程失败");
}
