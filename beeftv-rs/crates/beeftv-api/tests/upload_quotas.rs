use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
#[allow(dead_code)]
mod support;

#[tokio::test]
async fn concurrent_reservations_replay_once_cancel_and_reject_cross_account_requests() {
    let (app, owner) = support::account_app().await;
    let other = support::register(&app, "unrelated").await;
    const START: &str = "/api/resources/uploads";
    let spec = |key: &str, mb: i64| json!({"idempotencyKey":key,"size":mb<<20,"kind":"video","fileName":"feature.mp4"});
    let start = |body: Value| support::request(&app, Method::POST, START, &owner, Some(body));
    let a = spec("first", 600);
    let (status, res) = start(a.clone()).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let session = &res["data"];
    assert_eq!(session["chunkCount"], 75);
    assert_eq!(session["chunkSize"], 8 << 20);
    assert_eq!(start(a.clone()).await.1["data"], *session);
    assert_eq!(start(spec("first", 602)).await.0, StatusCode::CONFLICT);

    // 600 + 724 + 724 is exactly the default 2048 MiB limit. Exactly one contender may commit.
    let (left, right) = tokio::join!(start(spec("left", 724)), start(spec("right", 724)));
    let (won, denied) = if left.0 == StatusCode::OK {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(won.0, StatusCode::OK, "{won:?}");
    assert_eq!(denied.0, StatusCode::FORBIDDEN, "{denied:?}");
    assert_eq!(denied.1["code"], 40301);
    assert_eq!(denied.1["reason"], "quota_exceeded");
    let path = format!("{START}/{}", session["uploadId"].as_str().unwrap());
    assert_eq!(
        support::request(&app, Method::DELETE, &path, &other, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        support::request(&app, Method::POST, START, &other, Some(spec("first", 1500)))
            .await
            .0,
        StatusCode::OK
    );
    let cancelled = support::request(&app, Method::DELETE, &path, &owner, None).await;
    assert_eq!(cancelled.0, StatusCode::OK, "{cancelled:?}");
    assert_eq!(cancelled.1["data"]["cancelled"], true);
    assert_eq!(
        support::request(&app, Method::DELETE, &path, &owner, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(start(spec("released", 1100)).await.0, StatusCode::OK);
    assert_eq!(start(a).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        start(json!({"fileName":"large.bin","size":i64::MAX}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}
