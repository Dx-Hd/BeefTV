#[allow(dead_code)]
mod support;

use axum::http::{Method, StatusCode};
use serde_json::json;
use support::{account_app, request};

#[tokio::test]
async fn planning_is_read_only_preserves_track_order_and_never_accepts_browser_paths_as_render_inputs()
 {
    let (app, owner) = account_app().await;
    let payload = json!({"timeline":{"version":2,"durationMs":4000,"output":{"width":1280,"height":720,"fps":25,"sampleRate":48000},
        "tracks":[{"id":"v"},{"id":"muted","muted":true},{"id":"a"},{"id":"captions"},{"id":"hidden","visible":false}],
        "clips":[
          {"id":"title","trackId":"captions","kind":"subtitle","text":"雨后","startMs":2000,"durationMs":1000},
          {"id":"intro","trackId":"hidden","kind":"video","durationMs":10000,"nodeId":"private"},
          {"id":"v2","trackId":"muted","kind":"video","nodeId":"film","startMs":2000,"sourceStartMs":100,"durationMs":1000},
          {"id":"v1","trackId":"v","kind":"image","nodeId":"image","startMs":500,"durationMs":1500},
          {"id":"voice","trackId":"a","kind":"audio","nodeId":"voice","startMs":750,"durationMs":2000,"volume":0.6,"fadeInMs":100}
        ]},"sources":[{"id":"film","hasAudio":true,"hasVideo":true,"durationMs":1000},{"id":"image"},{"id":"voice","hasAudio":true}],
        "options":{"fps":30}});
    let post = |body| {
        request(
            &app,
            Method::POST,
            "/api/timeline/render-plan",
            &owner,
            Some(body),
        )
    };
    let (status, res) = post(payload.clone()).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let plan = &res["data"];
    assert_eq!(plan["output"]["fps"], 30);
    assert_eq!(plan["output"]["width"], 1280);
    assert_eq!(plan["durationMs"], 4000);
    assert_eq!(plan["segments"][0]["kind"], "gap");
    assert_eq!(plan["segments"][1]["sourceId"], "image");
    assert_eq!(plan["segments"][2]["sourceStartMs"], 100);
    assert_eq!(plan["segments"][2]["hasAudio"], false);
    assert_eq!(plan["segments"][3]["durationMs"], 1000);
    assert_eq!(plan["audio"][0]["fadeInMs"], 100);
    assert_eq!(plan["audio"][0]["volume"], 0.6);
    assert!(
        plan["subtitleSrt"]
            .as_str()
            .unwrap()
            .contains("00:00:02,000 --> 00:00:03,000\n雨后")
    );
    let mut hidden = payload.clone();
    hidden["options"]["burnSubtitles"] = json!(false);
    assert!(post(hidden).await.1["data"]["subtitleSrt"].is_null());
    for (key, replacement) in [
        ("/timeline/output/width", json!(123)),
        ("/timeline/clips/2/startMs", json!(1999)),
        ("/sources/0/durationMs", json!(999)),
        ("/sources/2/hasAudio", json!(false)),
    ] {
        let mut bad = payload.clone();
        *bad.pointer_mut(key).unwrap() = replacement;
        assert_eq!(post(bad).await.0, StatusCode::BAD_REQUEST, "{key}");
    }
    let mut body = payload;
    body["timeline"]["clips"][3]["directMedia"] = json!({"storageKey":"file:unknown"});
    let (status, _) = request(
        &app,
        Method::POST,
        "/api/timeline/renders",
        &owner,
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, tasks) = request(&app, Method::GET, "/api/tasks", &owner, None).await;
    assert!(
        tasks["data"].as_array().is_some_and(Vec::is_empty) || tasks["data"]["tasks"] == json!([]),
        "{tasks}"
    );
}

#[tokio::test]
async fn specialized_endpoints_reject_generic_admission_and_unknown_resources() {
    let (app, owner) = account_app().await;
    for kind in ["timeline_render", "timeline_transcription"] {
        let (status, _) = request(
            &app,
            Method::POST,
            "/api/tasks",
            &owner,
            Some(json!({"type":kind,"input":{"resourceId":"unknown"}})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    for data in [
        json!({"resourceId":"other","model":"unavailable"}),
        json!({"resourceId":""}),
        json!({"resourceId":"other","language":"zh\r\nextra"}),
    ] {
        let (status, res) = request(
            &app,
            Method::POST,
            "/api/timeline/transcriptions",
            &owner,
            Some(data),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    }
}
