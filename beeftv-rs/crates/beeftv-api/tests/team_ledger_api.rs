mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use serde_json::{Value, json};
use support::{account_app, register, request, team_app};

async fn ok(app: &Router, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
    let (status, resp) = request(app, method, path, token, body).await;
    assert_eq!(status, StatusCode::OK, "{path} {resp}");
    assert_eq!(resp["code"], 0);
    resp["data"].clone()
}

#[tokio::test]
async fn correction_is_atomic_audited_replayable_and_paged() {
    let (app, owner) = account_app().await;
    let created = ok(
        &app,
        Method::POST,
        "/api/team/account/teams",
        &owner,
        Some(json!({"name":"剧组"})),
    )
    .await;
    let member = created["session"].as_str().unwrap();
    let team = created["team"]["id"].as_str().unwrap();
    let base = format!("/api/team/account/point-admin/teams/{team}");
    let grant = ok(
        &app,
        Method::POST,
        &format!("{base}/points/grants"),
        &owner,
        Some(json!({"operationId":"grant-a","amount":100,"note":"内部备注"})),
    )
    .await;
    let original = grant["event"]["id"].as_str().unwrap();
    let page = ok(
        &app,
        Method::GET,
        &format!("{base}/ledger?size=1&page=1"),
        &owner,
        None,
    )
    .await;
    let snapshot = page["snapshot"].as_i64().unwrap();
    assert_eq!(page["total"], 1);
    let corrections = format!("{base}/ledger/{original}/corrections");
    let correction = |op: &str| json!({"operationId":op,"expectedTotal":100,"correctedTotal":80,"reason":"更正数量"});
    let send = |op: &str| {
        request(
            &app,
            Method::POST,
            &corrections,
            &owner,
            Some(correction(op)),
        )
    };
    let (first, second) = tokio::join!(send("adjust-a"), send("adjust-b"));
    let (saved, stale) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    assert_eq!(stale.0, StatusCode::CONFLICT);
    assert_eq!(stale.1["reason"], "team_point_grant_changed");
    let receipt = &saved.1["data"];
    assert_eq!(receipt["amount"], -20);
    assert_eq!(receipt["sourceEventId"], original);
    let next=ok(&app,Method::POST,&corrections,&owner,
        Some(json!({"operationId":"adjust-new","expectedTotal":80,"correctedTotal":90,"reason":"补发"}))).await;
    assert_eq!(next["amount"], 10);
    assert_eq!(
        send(receipt["operationId"].as_str().unwrap()).await.1["data"],
        *receipt
    );
    let old = ok(
        &app,
        Method::GET,
        &format!("{base}/ledger?snapshot={snapshot}"),
        &owner,
        None,
    )
    .await;
    assert_eq!(old["total"], 1);
    let entries = ok(
        &app,
        Method::GET,
        &format!("{base}/ledger?eventId={original}"),
        &owner,
        None,
    )
    .await;
    let item = &entries["items"][0];
    assert_eq!(item["effectiveTotal"], 90);
    assert_eq!(item["actorName"], "teamowner");
    assert_eq!(item["balanceBefore"], 0);
    assert_eq!(item["balanceAfter"], 100);
    let all=ok(&app,Method::GET,&format!("{base}/ledger?kind=grant_correction&from=2000-01-01T00:00:00Z&until=2200-01-01T00:00:00Z"),&owner,None).await;
    assert_eq!(all["total"], 2);
    let latest = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["correctedTotal"] == 90)
        .unwrap();
    assert_eq!(latest["balanceAfter"], 90);
    assert_eq!(latest["balanceBefore"], 80);
    let points = ok(&app, Method::GET, "/api/team/points", member, None).await;
    assert_eq!(points["account"]["balance"], 90);
    for event in points["events"].as_array().unwrap() {
        for field in ["operationId", "actorId", "note", "memberId"] {
            assert_eq!(event[field], "");
        }
    }
    let debit = format!("/api/teams/{team}/credits");
    ok(
        &app,
        Method::POST,
        &debit,
        &owner,
        Some(json!({"delta":-85,"operationId":"consume"})),
    )
    .await;
    let (status, fail) = request(
        &app,
        Method::POST,
        &corrections,
        &owner,
        Some(json!({"operationId":"void","expectedTotal":90,"correctedTotal":0,"reason":"撤销"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(fail["reason"], "team_point_correction_funds");
    assert_eq!(
        ok(&app, Method::GET, &base, &owner, None).await["account"]["balance"],
        5
    );
}

#[tokio::test]
async fn member_limit_uses_revision_and_usage_has_role_scope() {
    let (app, owner) = account_app().await;
    let user = register(&app, "editor-one").await;
    let admin = support::create_team(&app, &owner, "团队").await;
    let invite = ok(
        &app,
        Method::POST,
        "/api/team/invitations",
        &admin,
        Some(json!({"role":"editor","hours":12})),
    )
    .await;
    let joined = ok(
        &app,
        Method::POST,
        "/api/team/account/join",
        &user,
        Some(json!({"invitation":invite["code"]})),
    )
    .await;
    let session = joined["session"].as_str().unwrap();
    let team = joined["member"]["teamId"].as_str().unwrap();
    let member = joined["member"]["id"].as_str().unwrap();
    let base = format!("/api/team/account/point-admin/teams/{team}");
    let limit = format!("{base}/members/{member}/point-limit");
    let local = format!("/api/teams/{team}/members/{member}/point-limit");
    ok(
        &app,
        Method::POST,
        &format!("{base}/points/grants"),
        &owner,
        Some(json!({"operationId":"grant","amount":30})),
    )
    .await;
    let set = json!({"revision":0,"limit":10});
    assert_eq!(
        request(&app, Method::PUT, &limit, &user, Some(set.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    ok(&app, Method::PUT, &limit, &owner, Some(set.clone())).await;
    assert_eq!(
        request(&app, Method::PUT, &local, &owner, Some(set))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let usage = ok(&app, Method::GET, "/api/team/points/usage", session, None).await;
    assert_eq!(usage.as_array().unwrap().len(), 1);
    assert_eq!(usage[0]["memberId"], member);
    assert_eq!(usage[0]["limit"], 10);
    assert_eq!(usage[0]["limitRevision"], 1);
    assert_eq!(
        ok(&app, Method::GET, "/api/team/points/usage", &admin, None)
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let available = ok(
        &app,
        Method::GET,
        "/api/team/points/availability?required=20",
        session,
        None,
    )
    .await;
    assert_eq!(available["shortage"], "member");
    assert_eq!(available["available"], 10);
    let ledger = ok(
        &app,
        Method::GET,
        &format!("{base}/ledger?memberId={member}&kind=limit"),
        &owner,
        None,
    )
    .await;
    assert_eq!(ledger["total"], 1);
    assert_eq!(ledger["items"][0]["memberName"], "editor-one");
    ok(
        &app,
        Method::PUT,
        &local,
        &owner,
        Some(json!({"limit":null,"revision":1})),
    )
    .await;
    let available = ok(
        &app,
        Method::GET,
        "/api/team/points/availability?required=40",
        session,
        None,
    )
    .await;
    assert!(available["memberRemaining"].is_null());
    assert_eq!(available["shortage"], "team");
    let no_cost = ok(
        &app,
        Method::GET,
        &format!("/api/teams/{team}/generation-costs?offset=0"),
        &owner,
        None,
    )
    .await;
    assert_eq!(no_cost, json!([]));
    assert_eq!(
        request(
            &app,
            Method::GET,
            &format!("{base}/ledger?page=0"),
            &owner,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn a_member_token_cannot_access_the_account_ledger() {
    let (app, member) = team_app().await;
    let identity = ok(&app, Method::GET, "/api/team/me", &member, None).await;
    let team = identity["teamId"].as_str().unwrap();
    let ledger = format!("/api/team/account/point-admin/teams/{team}/ledger");
    assert_eq!(
        request(&app, Method::GET, &ledger, &member, None).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn cookie_writes_require_current_account_binding_even_on_the_account_alias() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let (app, admin) = account_app().await;
    let account = ok(&app, Method::GET, "/api/team/account/me", &admin, None).await;
    let id = account["user"]["id"].as_str().unwrap();
    let member = support::create_team(&app, &admin, "team").await;
    let identity = ok(&app, Method::GET, "/api/team/me", &member, None).await;
    let team = identity["teamId"].as_str().unwrap();
    let endpoint = format!("/api/team/account/point-admin/teams/{team}/points/grants");
    for (binding, expected) in [
        (None, StatusCode::CONFLICT),
        (Some("other-account"), StatusCode::CONFLICT),
        (Some(id), StatusCode::OK),
    ] {
        let mut req = Request::post(&endpoint)
            .header("content-type", "application/json")
            .header("cookie", format!("dxtv_team_session={admin}"));
        if let Some(value) = binding {
            req = req.header("x-dxtv-account", value);
        }
        let body = json!({"operationId":"cookie","amount":8,"expectedBalance":0});
        let response = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert_eq!(
        ok(&app, Method::GET, "/api/team/points", &member, None).await["account"]["balance"],
        8
    );
}

#[tokio::test]
async fn local_authority_is_only_for_requests_without_account_credentials() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    let app = support::workspace(false).await;
    let created = ok(
        &app,
        Method::POST,
        "/api/teams",
        "",
        Some(json!({"name":"local","initialCredits":7})),
    )
    .await;
    let team = created["id"].as_str().unwrap();
    let points = format!("/api/teams/{team}/points");
    let grant = format!("{points}/grants");
    let payload = json!({"operationId":"new","amount":10,"expectedBalance":7});
    let admin = register(&app, "local-admin").await;
    let regular = register(&app, "local-member").await;
    let other_member = support::create_team(&app, &regular, "another-team").await;
    let other = ok(&app, Method::GET, "/api/team/account/me", &regular, None).await;
    for (token, expected) in [
        (regular.as_str(), StatusCode::FORBIDDEN),
        (other_member.as_str(), StatusCode::UNAUTHORIZED),
        ("expired", StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(
            request(&app, Method::POST, &grant, token, Some(payload.clone()))
                .await
                .0,
            expected
        );
    }
    for (name, value, expected) in [
        ("authorization", "Bearer ", StatusCode::UNAUTHORIZED),
        ("x-beeftv-session", "stale", StatusCode::UNAUTHORIZED),
        (
            "x-dxtv-account",
            other["user"]["id"].as_str().unwrap(),
            StatusCode::CONFLICT,
        ),
    ] {
        let request = Request::post(&grant)
            .header("cookie", format!("dxtv_team_session={admin}"))
            .header(name, value)
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{name}");
    }
    assert_eq!(
        ok(&app, Method::GET, &points, "", None).await["account"]["balance"],
        7
    );
    let receipt = ok(&app, Method::POST, &grant, "", Some(payload)).await;
    assert_eq!(receipt["account"]["balance"], 17);
    let authenticated_only = format!("/api/team/account/point-admin/teams/{team}");
    assert_eq!(
        request(&app, Method::GET, &authenticated_only, "", None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ok(&app, Method::GET, &authenticated_only, &admin, None).await["account"]["balance"],
        17
    );
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/api/settings/point-rates",
            &regular,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ok(&app, Method::GET, "/api/settings/point-rates", "", None).await["revision"],
        0
    );
}
