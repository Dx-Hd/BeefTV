use super::*;
use std::fs;

#[tokio::test]
async fn user_scoped_web_and_skill_permissions_follow_same_snapshot() {
    let db = new_db().await;
    let dir = db.data_dir().join("bundled");
    let plugin = dir.join("beeftv-plugin-market");
    fs::create_dir_all(plugin.join("skills/test")).unwrap();
    fs::write(plugin.join("package.json"),json!({
        "name":"beeftv-plugin-market","version":"1.0.0",
        "beeftv":{"client":"./main.js","configuration":{"fields":[{"name":"theme","type":"text"}]}}
    }).to_string()).unwrap();
    fs::write(plugin.join("main.js"), "export function activate(){}").unwrap();
    fs::write(
        plugin.join("skills/test/SKILL.md"),
        "---\nname: sample\ndescription: sample\n---\nhello",
    )
    .unwrap();
    let dir = dir.to_str().unwrap();
    let (router, reg) = app(&db, dir).await;
    let admin = register(&router, "supervisor").await;
    let alice = register(&router, "alice").await;
    let bob = register(&router, "bob").await;
    let accounts = repo::list_all_team_users(db.pool()).await.unwrap();
    let user = |login: &str| {
        accounts
            .iter()
            .find(|a| a.login == login)
            .unwrap()
            .id
            .as_str()
    };
    let anonymous = reg.for_user("");
    let clone = anonymous.clone();
    assert!(anonymous.skill_packages().is_empty());
    assert!(clone.bind_primary_once(user("alice")));
    assert!(!anonymous.bind_primary_once(user("bob")));
    let peer = reg.for_user(user("bob"));
    let (old_rev, skills) = anonymous.skill_snapshot();
    assert_eq!(skills.len(), 1);
    let path = "/api/plugins/beeftv-plugin-market/activation";
    let file = "/api/plugins/beeftv-plugin-market/files/main.js";
    let (code, r) = request(
        &router,
        Method::PUT,
        path,
        &alice,
        Some(json!({"enabled":false})),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{r}");
    assert!(clone.skill_revision() > old_rev);
    assert!(anonymous.skill_packages().is_empty());
    assert_eq!(peer.skill_packages().len(), 1);
    assert_eq!(
        request(&router, Method::GET, file, &alice, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (code, _, bytes) = raw(
        &router,
        Request::get(file)
            .header("authorization", format!("Bearer {bob}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let (router, reg) = app(&db, dir).await;
    assert!(reg.for_user(user("alice")).skill_packages().is_empty());
    assert_eq!(reg.for_user(user("bob")).skill_packages().len(), 1);
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/beeftv-plugin-market/disable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(reg.for_user(user("bob")).skill_packages().is_empty());
    assert_eq!(
        request(&router, Method::GET, file, &bob, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &router,
            Method::PUT,
            path,
            &alice,
            Some(json!({"enabled":true}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn legacy_file_registry_migrates_once_and_explicit_platform_state_wins() {
    let db = new_db().await;
    let legacy = db.data_dir().join("plugin_registry.json");
    fs::write(&legacy,json!([{"id":"go-plugin","manifest":manifest("go-plugin","go-protocol"),
        "source":"uploaded","installedAt":"2025-01-01T00:00:00Z","updatedAt":"2025-01-02T00:00:00Z"}]).to_string()).unwrap();
    let (router, reg) = app(&db, "").await;
    let admin = register(&router, "goadmin").await;
    assert!(reg.get("old-media").is_some());
    let (code, _) = request(
        &router,
        Method::POST,
        "/api/plugins/go-plugin/disable",
        &admin,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    fs::write(&legacy, "[]").unwrap();
    let (router, reg) = app(&db, "").await;
    assert!(reg.get("go-protocol").is_none());
    let records = get(&router, "/api/plugins", &admin).await;
    let item = records["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["manifest"]["id"] == "go-plugin")
        .unwrap();
    assert_eq!(item["installedAt"], "2025-01-01T00:00:00Z");
    assert_eq!(item["status"], "disabled");
    assert_eq!(
        request(
            &router,
            Method::POST,
            "/api/plugins/go-plugin/enable",
            &admin,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(reg.get("go-protocol").is_some());
}
