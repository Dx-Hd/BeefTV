mod support;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};
use support::{account_app, register, request, team_app};
use tower::ServiceExt;
use uuid::Uuid;

async fn bootstrap(app: &axum::Router, token: &str) -> Value {
    let (status, v) = request(app, Method::GET, "/api/workspace/bootstrap", token, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

#[tokio::test]
async fn login_selects_persistent_personal_data_and_rejects_stale_browser_binding() {
    let (app, owner) = account_app().await;
    let user = json!({"login":"second-person","displayName":"Second","password":Uuid::new_v4().to_string()});
    let (status, registered) = request(
        &app,
        Method::POST,
        "/api/team/register",
        "",
        Some(user.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    let other = registered["data"]["session"].as_str().unwrap();
    let a = bootstrap(&app, &owner).await;
    let b = bootstrap(&app, other).await;
    assert_eq!(a["user"]["role"], "admin");
    assert_eq!(b["user"]["role"], "user");
    assert_ne!(a["workspace"]["id"], b["workspace"]["id"]);
    for (token, name, foreign) in [
        (owner.as_str(), "first", other),
        (other, "second", owner.as_str()),
    ] {
        let (status, v) = request(
            &app,
            Method::POST,
            "/api/canvas/projects",
            token,
            Some(json!({"id":"same-id","title":name})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (status, v) = request(
            &app,
            Method::POST,
            "/api/assets",
            token,
            Some(json!({"kind":"image","title":name})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let path = format!("/api/assets/{}", v["data"]["id"].as_str().unwrap());
        assert_eq!(
            request(&app, Method::GET, &path, foreign, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, Method::DELETE, &path, foreign, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, Method::GET, &path, token, None).await.1["data"]["asset"]["title"],
            name
        );
    }
    let (status, relogged) = request(
        &app,
        Method::POST,
        "/api/team/account/login",
        "",
        Some(user),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{relogged}");
    let fresh = relogged["data"]["session"].as_str().unwrap();
    assert_eq!(bootstrap(&app, fresh).await, b);
    for (token, title) in [(owner.as_str(), "first"), (fresh, "second")] {
        assert_eq!(
            request(
                &app,
                Method::GET,
                "/api/canvas/projects/same-id",
                token,
                None
            )
            .await
            .1["data"]["title"],
            title
        );
    }
    for (binding, expected) in [
        (None, StatusCode::CONFLICT),
        (a["user"]["id"].as_str(), StatusCode::CONFLICT),
        (b["user"]["id"].as_str(), StatusCode::OK),
    ] {
        let mut req = Request::builder()
            .uri("/api/canvas/projects/same-id")
            .header("cookie", format!("dxtv_team_session={fresh}"));
        if let Some(id) = binding {
            req = req.header("x-dxtv-personal-account", id);
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn grants_are_independent_revocable_and_cannot_delegate_user_management() {
    let (app, admin) = account_app().await;
    let user = register(&app, "member-two").await;
    let b = bootstrap(&app, &user).await;
    let grant = format!(
        "/api/team/account/system-permissions/{}",
        b["user"]["id"].as_str().unwrap()
    );
    let scopes = [
        ("channels", "/api/settings/providers"),
        ("storage", "/api/settings/reference-storage"),
        ("agents", "/api/system-config/assistant/settings"),
        ("points", "/api/system-config/settings/point-rates"),
    ];
    for permission in ["", "channels", "storage", "agents", "points", ""] {
        let list = if permission.is_empty() {
            vec![]
        } else {
            vec![permission]
        };
        let payload = json!({"permissions":list});
        let (status, v) = request(&app, Method::PUT, &grant, &admin, Some(payload.clone())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        for (scope, path) in scopes {
            let (status, v) = request(&app, Method::GET, path, &user, None).await;
            assert_eq!(
                status,
                if scope == permission {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                },
                "{scope} {permission} {v}"
            );
        }
        for (method, path) in [
            (Method::GET, "/api/teams"),
            (Method::POST, "/api/teams"),
            (Method::PUT, grant.as_str()),
            (Method::POST, "/api/system-config/tasks"),
        ] {
            let (status, _) = request(&app, method, path, &user, Some(payload.clone())).await;
            assert!(
                matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                "{path} {status}"
            );
        }
    }
    for (method, path) in [
        (Method::PUT, "/api/settings/reference-storage"),
        (Method::POST, "/api/settings/providers"),
        (Method::PATCH, "/api/system-config/assistant/settings"),
        (Method::PUT, "/api/system-config/workspace/model-config"),
    ] {
        assert_eq!(
            request(&app, method, path, &user, Some(json!({}))).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let (app, member) = team_app().await;
    assert_eq!(
        request(&app, Method::GET, "/api/workspace/bootstrap", &member, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn provider_saved_keys_never_move_to_a_different_endpoint() {
    let (app, admin) = account_app().await;
    let path = "/api/settings/providers";
    let mut cfg = json!({"name":"test","provider":"custom","baseUrl":"https://example.test","apiKey":"private-test-key","secretKey":"private-test-secret"});
    let (status, first) = request(&app, Method::POST, path, &admin, Some(cfg.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(!first.to_string().contains("private-test"));
    cfg["id"] = first["data"]["id"].clone();
    cfg["apiKey"] = json!(" ");
    cfg["secretKey"] = json!("");
    for (url, kept) in [
        ("https://example.test/", true),
        ("https://second.test", false),
    ] {
        cfg["baseUrl"] = json!(url);
        let (status, saved) = request(&app, Method::POST, path, &admin, Some(cfg.clone())).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["data"]["hasApiKey"], kept);
        assert_eq!(saved["data"]["hasSecretKey"], kept);
    }
    cfg["extraJson"] = json!(r#"{"Authorization":"private-test-key"}"#);
    assert_eq!(
        request(&app, Method::POST, path, &admin, Some(cfg)).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn skill_inline_file_requires_the_owning_site_session_and_exact_account() {
    let (app, owner) = account_app().await;
    let id = bootstrap(&app, &owner).await["user"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status,body)=request(&app,Method::POST,"/api/skills",&owner,Some(json!({"skillName":"Demo","description":"sample","instruction":"one note","isPrivate":true}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let key = body["data"]["skill"]["skillId"].as_str().unwrap();
    let other = register(&app, "other-user").await;
    for (tail, token, expected) in [
        (
            "file/raw?path=SKILL.md".into(),
            &owner,
            StatusCode::CONFLICT,
        ),
        (
            format!("file/raw?path=SKILL.md&account={id}"),
            &owner,
            StatusCode::OK,
        ),
        (
            format!("file/raw?path=SKILL.md&account={id}&account=other"),
            &owner,
            StatusCode::CONFLICT,
        ),
        (
            format!("file/raw?path=SKILL.md&account={id}"),
            &other,
            StatusCode::CONFLICT,
        ),
        (format!("files?account={id}"), &owner, StatusCode::CONFLICT),
    ] {
        let req = Request::builder()
            .uri(format!("/api/skills/{key}/{tail}"))
            .header("cookie", format!("dxtv_team_session={token}"))
            .body(Body::empty())
            .unwrap();
        let r = app.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), expected, "{tail}");
    }
}
