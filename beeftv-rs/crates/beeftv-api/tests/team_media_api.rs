mod support;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use support::{request, team_app};
use tower::ServiceExt as _;

async fn upload(app: &Router, token: &str, key: &str, bytes: &str) -> (StatusCode, Value) {
    let body = format!(
        "--test-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"A.png\"\r\nContent-Type: image/png\r\n\r\n{bytes}\r\n\
         --test-boundary\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nimage\r\n\
         --test-boundary\r\nContent-Disposition: form-data; name=\"width\"\r\n\r\n320\r\n\
         --test-boundary\r\nContent-Disposition: form-data; name=\"height\"\r\n\r\n180\r\n\
         --test-boundary--\r\n"
    );
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/team/resources")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(
                    header::CONTENT_TYPE,
                    "multipart/form-data; boundary=test-boundary",
                )
                .header("x-idempotency-key", key)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn team_card_keeps_exact_count_and_late_cover_without_private_metadata() {
    let (app, token) = team_app().await;
    let (status, media) = upload(&app, &token, "large-card", "frame").await;
    assert_eq!(status, StatusCode::OK);
    let key = format!("resource:{}", media["data"]["id"].as_str().unwrap());
    let mut nodes = (0..999)
        .map(|i| json!({"id": format!("n{i}"), "type": "text", "metadata":{"content":"private-dialogue"}}))
        .collect::<Vec<_>>();
    nodes.push(json!({"id":"cover","type":"image","metadata":{
        "storageKey":key,"prompt":"private-prompt","content":"https://example.invalid/private-frame"
    }}));
    let (status, body) = request(
        &app,
        Method::POST,
        "/api/team/canvases",
        &token,
        Some(json!({"document":{"id":"large-team-card","title":"百镜","revision":0,"nodes":nodes,"connections":[]}})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = request(&app, Method::GET, "/api/team/canvases", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let card = &body["data"][0];
    assert_eq!(card["nodeCount"], 1000);
    let nodes = card["nodes"].as_array().unwrap();
    assert!(nodes.len() <= 16);
    assert!(
        nodes
            .iter()
            .any(|n| n["id"] == "cover" && n["metadata"]["storageKey"] == key)
    );
    assert!(!card.to_string().contains("private-"));
    let (_, full) = request(
        &app,
        Method::GET,
        "/api/team/canvases/large-team-card",
        &token,
        None,
    )
    .await;
    assert_eq!(full["data"]["nodes"].as_array().unwrap().len(), 1000);
}

#[tokio::test]
async fn storyboard_reopens_with_media_in_the_selected_team_and_viewers_cannot_write() {
    let (app, account) = support::account_app().await;
    let first = support::create_team(&app, &account, "第一组").await;
    let owner = support::create_team(&app, &account, "分镜组").await;
    let post = |path: &str, token: &str, value: Value| {
        let (path, token) = (path.to_owned(), token.to_owned());
        let app = &app;
        async move {
            let (status, result) = request(app, Method::POST, &path, &token, Some(value)).await;
            assert_eq!(status, StatusCode::OK, "{result}");
            result["data"].clone()
        }
    };
    let project = post("/api/team/projects", &owner, json!({"name":"第一集"})).await;
    let (status, media) = upload(&app, &owner, "storyboard-one", "test-frame").await;
    assert_eq!(status, StatusCode::OK);
    let rid = media["data"]["id"].as_str().unwrap();
    let key = format!("resource:{rid}");
    post(
        "/api/team/assets",
        &owner,
        json!({"document":{
            "id":"sbi-image","kind":"image","title":"A.png","data":{"storageKey":key}
        }}),
    )
    .await;
    let nodes = json!([
        {"id":"img","type":"image","metadata":{"assetId":"sbi-image","storageKey":key}},
        {"id":"script","type":"script","metadata":{"storyboard":{"rows":[{
            "id":"r1","sourcePart":"01","dialogue":"第一句","durationSeconds":4,
            "videoNodeId":"shot","assetBindings":[{"nodeId":"img"}]
        }]}}},
        {"id":"shot","type":"video","metadata":{"prompt":"镜头前推","size":"9:16","seconds":5}}
    ]);
    let connections =
        json!([{"id":"e1","fromNodeId":"img","toNodeId":"shot","storyboardRowId":"r1"}]);
    post(
        "/api/team/canvases",
        &owner,
        json!({"document":{
            "id":"sbi-test","title":"分镜","revision":0,"nodes":nodes,"connections":connections
        }}),
    )
    .await;
    let url = "/api/team/canvases/sbi-test";
    let (status, assigned) = request(
        &app,
        Method::PUT,
        &format!("{url}/project"),
        &owner,
        Some(json!({"revision":1,"projectId":project["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{assigned}");
    let (status, result) = request(
        &app,
        Method::PUT,
        url,
        &owner,
        Some(json!({"revision":2,"document":{"title":"第二版"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["document"]["revision"], 3);
    for path in [
        "/api/team/assets/sbi-image",
        &format!("/api/team/resources/{rid}"),
        url,
    ] {
        assert_eq!(
            request(&app, Method::GET, path, &first, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let invite = post(
        "/api/team/invitations",
        &owner,
        json!({"role":"viewer","hours":1}),
    )
    .await;
    let other = support::register(&app, "reviewer").await;
    let invitation = json!({"invitation":invite["code"]});
    let entered = post("/api/team/account/join", &other, invitation.clone()).await;
    assert_eq!(entered["member"]["role"], "viewer");
    let viewer = entered["session"].as_str().unwrap();
    let (_, read) = request(&app, Method::GET, url, viewer, None).await;
    assert_eq!(read["data"]["projectId"], project["id"]);
    assert_eq!(read["data"]["nodes"], nodes);
    assert_eq!(read["data"]["connections"], connections);
    assert_eq!(read["data"]["title"], "第二版");
    let (_, asset) = request(
        &app,
        Method::GET,
        "/api/team/assets/sbi-image",
        viewer,
        None,
    )
    .await;
    assert_eq!(asset["data"]["data"]["storageKey"], key);
    assert_eq!(
        request(
            &app,
            Method::PUT,
            url,
            viewer,
            Some(json!({"revision":3,"document":{"title":"拒绝"}}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        upload(&app, viewer, "another-file", "test-frame").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            "/api/team/account/join",
            &other,
            Some(invitation)
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, Method::GET, "/api/resources", viewer, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    post("/api/team/logout", viewer, json!({})).await;
    assert_eq!(
        request(&app, Method::GET, url, viewer, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let entered = post(
        "/api/team/account/enter",
        &other,
        json!({"teamId": entered["member"]["teamId"]}),
    )
    .await;
    assert_ne!(entered["session"], viewer);
    assert_eq!(
        request(
            &app,
            Method::GET,
            url,
            entered["session"].as_str().unwrap(),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn concurrent_team_upload_replays_one_receipt_and_does_not_replace_the_original() {
    let (app, token) = team_app().await;
    assert_eq!(
        upload(&app, &token, "", "initial").await.0,
        StatusCode::BAD_REQUEST
    );
    let (first, second) = tokio::join!(
        upload(&app, &token, "shot-A", "initial"),
        upload(&app, &token, "shot-A", "initial")
    );
    assert_eq!(first.0, StatusCode::OK, "{first:?}");
    assert_eq!(second, first);
    let media = &first.1["data"];
    let id = media["id"].as_str().unwrap();
    assert_eq!(media["width"], 320);
    assert_eq!(media["height"], 180);
    assert!(media.get("objectKey").is_none());
    assert_eq!(
        upload(&app, &token, "shot-A", "changed").await.0,
        StatusCode::CONFLICT
    );
    let (status, result) = request(&app, Method::GET, "/api/team/resources", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["data"], json!([media]));
    let item_url = format!("/api/team/resources/{id}");
    assert_eq!(
        request(&app, Method::GET, &item_url, &token, None).await.1["data"],
        *media
    );
    let response = app
        .oneshot(
            Request::get(format!("{item_url}/file"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=1-3")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 1-3/7");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(
        &to_bytes(response.into_body(), 100).await.unwrap()[..],
        b"nit"
    );
}

#[tokio::test]
async fn team_asset_rejects_bad_references_and_stale_edits() {
    let (app, token) = team_app().await;
    let assets = "/api/team/assets";
    let missing = json!({"document": {
        "id": "asset-A", "title": "A", "kind": "image", "tags": [], "coverUrl": "",
        "data": { "storageKey": "resource:missing" }
    }});
    assert_eq!(
        request(&app, Method::POST, assets, &token, Some(missing))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let doc = json!({"document": {
        "id": "asset-A", "title": "A", "kind": "text", "tags": [], "coverUrl": "",
        "data": { "content": "draft" }
    }});
    let (status, created) = request(&app, Method::POST, assets, &token, Some(doc.clone())).await;
    assert_eq!(status, StatusCode::OK, "{created:?}");
    assert_eq!(
        request(&app, Method::POST, assets, &token, Some(doc))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let asset = "/api/team/assets/asset-A";
    let old = &created["data"]["teamRevision"];
    let edit = json!({"revision": old, "title": "A2", "content": "approved"});
    let (status, saved) = request(&app, Method::PATCH, asset, &token, Some(edit.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved:?}");
    assert_ne!(&saved["data"]["teamRevision"], old);
    assert_eq!(
        request(&app, Method::PATCH, asset, &token, Some(edit))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (status, current) = request(&app, Method::GET, asset, &token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current["data"]["data"]["content"], "approved");
    assert_eq!(current["data"]["title"], "A2");
}
