mod support;

use axum::http::{Method, StatusCode};
use serde_json::json;
use support::{account_app, register, request, team_app};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{Duration, timeout},
};

#[tokio::test]
async fn grants_are_idempotent_across_routes_and_reject_stale_balances() {
    let (app, owner) = account_app().await;
    let regular = register(&app, "regular-account").await;
    let (_, created) = request(
        &app,
        Method::POST,
        "/api/team/account/teams",
        &regular,
        Some(json!({"name":"小组"})),
    )
    .await;
    let id = created["data"]["team"]["id"].as_str().unwrap();
    let points = format!("/api/teams/{id}/points");
    let grant = format!("{points}/grants");
    let account_grant = format!("/api/team/account/point-admin/teams/{id}/points/grants");
    let payload = json!({"amount":30,"operationId":"grant.A","note":"首笔","expectedBalance":0});
    for path in [&grant, &account_grant] {
        assert_eq!(
            request(&app, Method::POST, path, &regular, Some(payload.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    let bypass = format!("/api/team/teams/{id}/credits");
    assert_eq!(
        request(
            &app,
            Method::POST,
            &bypass,
            &regular,
            Some(json!({"delta":30,"operationId":"extra"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            "/api/team/teams",
            &regular,
            Some(json!({"name":"X","initialCredits":50}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (a, b) = tokio::join!(
        request(&app, Method::POST, &grant, &owner, Some(payload.clone())),
        request(
            &app,
            Method::POST,
            &account_grant,
            &owner,
            Some(payload.clone())
        )
    );
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_eq!(b.0, StatusCode::OK, "{}", b.1);
    assert_eq!(a.1["data"]["event"]["id"], b.1["data"]["event"]["id"]);
    assert_eq!(b.1["data"]["account"]["balance"], 30);
    let (changed, _) = request(
        &app,
        Method::POST,
        &grant,
        &owner,
        Some(json!({"amount":31,"operationId":"grant.A","note":"首笔"})),
    )
    .await;
    assert_eq!(changed, StatusCode::CONFLICT);
    let (stale, res) = request(
        &app,
        Method::POST,
        &grant,
        &owner,
        Some(json!({"amount":31,"operationId":"grant.B","expectedBalance":0})),
    )
    .await;
    assert_eq!(stale, StatusCode::CONFLICT);
    assert_eq!(res["reason"], "team_point_balance_changed");
    for invalid in [
        json!({"amount":1}),
        json!({"amount":0,"operationId":"x"}),
        json!({"amount":-1,"operationId":"y"}),
    ] {
        assert_eq!(
            request(&app, Method::POST, &grant, &owner, Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let (_, detail) = request(&app, Method::GET, &points, &owner, None).await;
    assert_eq!(detail["data"]["events"].as_array().unwrap().len(), 1);
    assert_eq!(detail["data"]["account"]["balance"], 30);
    let (_, account) = request(&app, Method::GET, "/api/team/account/me", &regular, None).await;
    let permissions = format!(
        "/api/team/account/system-permissions/{}",
        account["data"]["user"]["id"].as_str().unwrap()
    );
    assert_eq!(
        request(
            &app,
            Method::PUT,
            &permissions,
            &owner,
            Some(json!({"permissions":["points"]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, Method::POST, &account_grant, &regular, Some(payload))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let team = format!("/api/teams/{id}");
    let admin = "/api/team/account/point-admin/teams";
    let base = format!("{admin}/{id}");
    let team_token = created["data"]["session"].as_str().unwrap();
    let me = request(&app, Method::GET, "/api/team/me", team_token, None)
        .await
        .1;
    let member = me["data"]["id"].as_str().unwrap();
    let event = a.1["data"]["event"]["id"].as_str().unwrap();
    for path in [
        admin.to_owned(),
        base.clone(),
        format!("{base}/ledger"),
        "/api/teams".to_owned(),
        points.clone(),
        format!("{points}/usage"),
        format!("{team}/generation-costs"),
    ] {
        let (status, response) = request(&app, Method::GET, &path, &regular, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} {response}");
    }
    let adjusted = json!({"delta":10,"operationId":"credit","expectedBalance":30});
    let fresh = json!({"amount":10,"operationId":"grant.B","expectedBalance":30});
    let limit = json!({"limit":10,"revision":0});
    for (method, path, body) in [
        (Method::POST, account_grant, fresh.clone()),
        (Method::POST, grant.clone(), fresh.clone()),
        (Method::POST, bypass, adjusted.clone()),
        (Method::POST, format!("{team}/credits"), adjusted),
        (
            Method::PUT,
            format!("{team}/members/{member}/point-limit"),
            limit.clone(),
        ),
        (
            Method::PUT,
            format!("{base}/members/{member}/point-limit"),
            limit,
        ),
        (
            Method::POST,
            format!("{base}/ledger/{event}/corrections"),
            json!({"operationId":"correct","expectedTotal":30,"correctedTotal":20,"reason":"更正"}),
        ),
        (
            Method::POST,
            format!("{team}/generation-costs/charge/resolution"),
            json!({"status":"refunded","note":"核对"}),
        ),
        (
            Method::POST,
            "/api/team/teams".to_owned(),
            json!({"name":"新组","initialCredits":1}),
        ),
    ] {
        let (status, response) = request(&app, method, &path, &regular, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} {response}");
    }
    let (_, detail) = request(&app, Method::GET, &points, &owner, None).await;
    assert_eq!(detail["data"]["events"].as_array().unwrap().len(), 1);
    assert_eq!(detail["data"]["account"]["balance"], 30);
    // The same sessions remain valid after a transfer. Authority follows the new administrator.
    let (status, transferred) = request(
        &app,
        Method::PATCH,
        &permissions,
        &owner,
        Some(json!({"transferSuperAdmin":true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{transferred}");
    assert_eq!(
        request(&app, Method::POST, &grant, &owner, Some(fresh.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, granted) = request(&app, Method::POST, &grant, &regular, Some(fresh)).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    assert_eq!(granted["data"]["account"]["balance"], 40);
}

#[tokio::test]
async fn member_session_cannot_administer_points() {
    let (app, member) = team_app().await;
    let (status, _) = request(
        &app,
        Method::GET,
        "/api/team/account/point-admin/teams",
        &member,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn redacted_catalog_read_uses_only_the_original_channel_endpoint() {
    let (app, owner) = account_app().await;
    let mock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", mock.local_addr().unwrap());
    let path = "/api/workspace/model-config";
    let config = json!({"channels":[{"id":"studio","baseUrl":base,"apiFormat":"openai","models":["demo"],
        "apiKey":"test-only-api","secretKey":"test-only-secondary","headers":[{"name":"x-customer","value":"test-only-header"}]}]});
    let (status, _) = request(
        &app,
        Method::PUT,
        path,
        &owner,
        Some(json!({"expectedRevision":1,"config":config})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, view) = request(&app, Method::GET, path, &owner, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!view.to_string().contains("test-only"));
    assert_eq!(view["data"]["config"]["channels"][0]["hasApiKey"], true);
    let saved = request(
        &app,
        Method::PUT,
        path,
        &owner,
        Some(json!({
            "expectedRevision":2,"config":view["data"]["config"]
        })),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    let catalog = |base_url: &str| {
        request(
            &app,
            Method::POST,
            "/api/ai/models",
            &owner,
            Some(json!({
                "baseUrl":base_url,"apiFormat":"openai","channelId":"studio","apiKey":""
            })),
        )
    };
    assert_eq!(
        catalog("https://other.invalid").await.0,
        StatusCode::BAD_REQUEST
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = mock.accept().await.unwrap();
        let mut bytes = Vec::new();
        while bytes.len() < 16384 && !bytes.windows(4).any(|b| b == b"\r\n\r\n") {
            let mut buffer = [0; 1024];
            let n = socket.read(&mut buffer).await.unwrap();
            assert!(n > 0);
            bytes.extend_from_slice(&buffer[..n]);
        }
        let request = String::from_utf8(bytes).unwrap().to_lowercase();
        assert!(request.contains("authorization: bearer test-only-api"));
        assert!(request.contains("x-customer: test-only-header"));
        let body = r#"{"data":[{"id":"demo"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let catalog = timeout(Duration::from_secs(8), catalog(&base))
        .await
        .unwrap();
    assert_eq!(catalog.0, StatusCode::OK, "{}", catalog.1);
    assert_eq!(catalog.1["data"]["models"][0]["id"], "demo");
    server.await.unwrap();
}
