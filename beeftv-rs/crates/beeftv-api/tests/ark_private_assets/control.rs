use super::*;
#[path = "../support/fixtures.rs"]
mod samples;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
    routing::{get, post},
};
use std::{
    collections::HashMap,
    sync::{Mutex, atomic::AtomicBool},
};

#[derive(Default)]
pub(super) struct Mock {
    pub groups: AtomicUsize,
    pub fallback: AtomicUsize,
    assets: AtomicUsize,
    polls: AtomicUsize,
    sources: Mutex<Vec<String>>,
    pub videos: AtomicUsize,
    received: Mutex<Vec<Value>>,
    pub reject: AtomicBool,
    pub fail_poll: AtomicBool,
    pub hold: AtomicBool,
    pub holding: AtomicBool,
}
impl Mock {
    pub fn count(&self) -> usize {
        self.assets.load(Ordering::SeqCst)
    }
    pub fn latest(&self) -> Value {
        self.received.lock().unwrap().last().unwrap().clone()
    }
    pub async fn verify_expired(&self) {
        let sources = self.sources.lock().unwrap().clone();
        assert_eq!(sources.len(), 2);
        for url in sources {
            assert_eq!(fetch(&url).await.status(), StatusCode::NOT_FOUND);
        }
    }
}
async fn fetch(url: &str) -> reqwest::Response {
    assert!(url.starts_with(&format!(
        "{}/api/resources/",
        std::env::var(PUBLIC).unwrap()
    )));
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap_or_else(|_| panic!("fixture did not respond"))
}

pub(super) fn api(mock: Arc<Mock>) -> Router {
    Router::new()
        .route("/", post(control))
        .route("/api/v3/contents/generations/tasks", post(video))
        .route("/api/plan/v3/contents/generations/tasks", post(video))
        .route("/api/v3/contents/generations/tasks/{id}", get(completed))
        .route(
            "/api/plan/v3/contents/generations/tasks/{id}",
            get(completed),
        )
        .route(
            "/video.mp4",
            get(|| async { ([("content-type", "video/mp4")], samples::mp4()) }),
        )
        .with_state(mock)
}
async fn control(
    State(s): State<Arc<Mock>>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
    Json(p): Json<Value>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(q["Version"], "2024-01-01");
    assert_eq!(q.len(), 2);
    let auth = h["authorization"].to_str().unwrap();
    assert!(
        auth.starts_with("HMAC-SHA256 Credential=fake-iam-")
            && auth.contains("/ap-southeast-1/ark/request")
    );
    assert!(h.contains_key("x-date") && h.contains_key("x-content-sha256"));
    assert_eq!(p["ProjectName"], "creative");
    let data = match q["Action"].as_str() {
        "CreateAssetGroup" => {
            assert_eq!(p["GroupType"], "AIGC");
            let n = s.groups.fetch_add(1, Ordering::SeqCst) + 1;
            json!({"Result":{"Group":{"Id":format!("group-{n}")}}})
        }
        "CreateAsset" => {
            if p["Moderation"].is_object() && s.count() == 0 {
                s.fallback.fetch_add(1, Ordering::SeqCst);
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        json!({"ResponseMetadata":{"Error":{"Code":"InvalidParameter.Moderation","Message":"unsupported"}}}),
                    ),
                );
            }
            let source = p["URL"].as_str().unwrap();
            let original = fetch(source).await;
            assert_eq!(original.status(), StatusCode::OK);
            let bytes = original.bytes().await.unwrap();
            let n = s.assets.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                assert!(p["Moderation"].is_null());
                let wrong = source.replace("/ark-source", "bad/ark-source");
                assert_eq!(fetch(&wrong).await.status(), StatusCode::NOT_FOUND);
                for _ in 0..3 {
                    assert_eq!(fetch(source).await.status(), StatusCode::OK);
                }
                assert_eq!(fetch(source).await.status(), StatusCode::NOT_FOUND);
            }
            match p["AssetType"].as_str().unwrap() {
                "Image" => assert_eq!(bytes.as_ref(), png().as_slice()),
                "Video" => assert_eq!(bytes.as_ref(), MP4),
                "Audio" => assert!(bytes.starts_with(b"RIFF")),
                _ => panic!("unexpected media type"),
            }
            s.sources.lock().unwrap().push(source.to_owned());
            json!({"Result":{"Asset":{"AssetID":format!("asset-{n}")}}})
        }
        "GetAsset" => {
            assert!(p["Id"].as_str().is_some_and(|v| v.starts_with("asset-")));
            assert!(p.get("AssetId").is_none());
            if s.hold.load(Ordering::SeqCst) {
                s.holding.store(true, Ordering::SeqCst);
                return (StatusCode::OK, Json(json!({"Status":"Processing"})));
            }
            if s.fail_poll.swap(false, Ordering::SeqCst) {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"ResponseMetadata":{"Error":{"Code":"Unavailable","Message":SK}}})),
                );
            }
            if s.reject.swap(false, Ordering::SeqCst) {
                json!({"Result":{"Status":"Failed","ErrorMessage":"not allowed"}})
            } else if s.polls.fetch_add(1, Ordering::SeqCst) == 0 {
                json!({"Result":{"Status":"Processing"}})
            } else {
                json!({"Data":{"Asset":{"Status":"Active","Id":p["Id"]}}})
            }
        }
        _ => panic!("unexpected action"),
    };
    (StatusCode::OK, Json(data))
}
async fn completed() -> Json<Value> {
    Json(
        json!({"id":"video-1","status":"succeeded","content":{"video_url":format!("{}/video.mp4",std::env::var(CONTROL).unwrap())}}),
    )
}
async fn video(
    State(s): State<Arc<Mock>>,
    headers: HeaderMap,
    Json(p): Json<Value>,
) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer fake-model-key");
    s.received.lock().unwrap().push(p["content"].clone());
    s.videos.fetch_add(1, Ordering::SeqCst);
    completed().await
}
