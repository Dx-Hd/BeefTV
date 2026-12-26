//! Exercise manual registration and the same gateway, middleware and SQLite stores as a real MCP client.
#[allow(dead_code)]
mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request},
};
use serde_json::{Value, json};
use std::collections::HashSet;
use support::{account_app, register, request};
use tower::ServiceExt;

struct Client {
    id: String,
    token: String,
}
impl Client {
    fn headers(&self) -> [(&str, &str); 1] {
        [("x-beeftv-client", &self.id)]
    }
    async fn get(&self, app: &Router, path: &str, status: u16) -> Value {
        send(
            app,
            Method::GET,
            path,
            &self.token,
            &self.headers(),
            None,
            status,
        )
        .await
    }
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    bearer: &str,
    more: &[(&str, &str)],
    body: Option<Value>,
    status: u16,
) -> Value {
    let mut r = Request::builder()
        .method(method.clone())
        .uri(format!("/api{path}"))
        .header("host", "studio.example")
        .header("authorization", format!("Bearer {bearer}"));
    for (name, value) in more {
        r = r.header(*name, *value);
    }
    let payload = if let Some(data) = body {
        r = r.header("content-type", "application/json");
        Body::from(data.to_string())
    } else {
        Body::empty()
    };
    let response = app.clone().oneshot(r.body(payload).unwrap()).await.unwrap();
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let code = response.status().as_u16();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4 << 20).await.unwrap()).unwrap();
    assert_eq!(code, status, "{method} {path} {:?}", body["reason"]);
    assert_eq!(body["code"] == 0, code == 200);
    body["data"].clone()
}

async fn ticket(app: &Router, session: &str) -> String {
    send(
        app,
        Method::POST,
        "/assistant/ui-session",
        session,
        &[("origin", "https://studio.example")],
        Some(json!({})),
        200,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .into()
}
async fn grant(app: &Router, session: &str, ticket: &str, spec: Value) -> Client {
    let issued = send(
        app,
        Method::POST,
        "/agent-clients",
        session,
        &[
            ("origin", "https://studio.example"),
            ("x-beeftv-ui-session", ticket),
        ],
        Some(spec),
        200,
    )
    .await;
    let id = issued["client"]["id"].as_str().unwrap().to_owned();
    let token = issued["token"].as_str().unwrap().to_owned();
    assert!(issued["client"]["lastUsedAt"].is_null());
    let config: Value = serde_json::from_str(issued["setup"]["json"].as_str().unwrap()).unwrap();
    let binding = &config["mcpServers"]["beefTV"];
    assert_eq!(binding["command"], "beeftv-mcp");
    assert_eq!(
        binding["args"],
        json!([
            "--api-base",
            "https://studio.example/api",
            "--client-id",
            id
        ])
    );
    assert_eq!(binding["env"]["BEEFTV_CLIENT_TOKEN"], token);
    assert!(!issued.to_string().contains(session));
    Client { id, token }
}

#[tokio::test]
async fn read_only_discovery_enforcement_mixed_credentials_and_revocation() {
    let (app, owner) = account_app().await;
    let ticket = ticket(&app, &owner).await;
    let ui = [("x-beeftv-ui-session", ticket.as_str())];
    send(&app, Method::GET, "/agent-clients", &owner, &[], None, 403).await;
    for spec in [
        json!({}),
        json!({"kind":"unknown"}),
        json!({"kind":"other","approvalMode":"auto"}),
    ] {
        send(
            &app,
            Method::POST,
            "/agent-clients",
            &owner,
            &ui,
            Some(spec),
            400,
        )
        .await;
    }
    let c = grant(
        &app,
        &owner,
        &ticket,
        json!({"kind":"codex","label":"design"}),
    )
    .await;
    let before = send(&app, Method::GET, "/agent-clients", &owner, &ui, None, 200).await;
    assert!(before["cli"]["requiresLocalInstall"] == true);
    assert_eq!(before["clients"][0]["mode"], "read-only");
    assert!(before["clients"][0]["lastUsedAt"].is_null());
    for key in ["tokenHash", "token_hash", &c.token] {
        assert!(!before.to_string().contains(key));
    }
    let ops = c.get(&app, "/ops", 200).await;
    assert_eq!(ops["readOnly"], true);
    assert!(
        ops["ops"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["readOnly"] == true)
    );
    assert!(
        ops["ops"]
            .as_array()
            .unwrap()
            .iter()
            .all(|op| op["id"] != "media.review")
    );
    send(
        &app,
        Method::POST,
        "/ops/media.review",
        &c.token,
        &c.headers(),
        Some(json!({})),
        403,
    )
    .await;
    let tools = c.get(&app, "/business/tools", 200).await;
    let rows = tools["tools"].as_array().unwrap();
    assert_eq!(tools["readOnly"], true);
    assert!(
        rows.iter()
            .all(|v| v["readOnly"] == true && v["submitsGeneration"] == false)
    );
    assert!(rows.iter().any(|v| v["path"] == "/assets/:id"
        && v["params"]["properties"]["path"]["required"] == json!(["id"])));
    assert!(
        rows.iter()
            .any(|v| v["path"] == "/settings/prompt-templates")
    );
    for path in [
        "/agent-clients",
        "/ops/clients",
        "/diagnostics",
        "/system-config/assistant/settings",
        "/team/account/teams",
        "/settings/providers",
        "/skills/market/publish-plans",
        "/assistant/status",
        "/workspace/model-config",
    ] {
        c.get(&app, path, 403).await;
    }
    for path in [
        "/assets",
        "/ops/canvas.create",
        "/ops/skill.publish.prepare",
        "/tasks",
        "/ops/orders/no/approve",
        "/skills/market/authorization/start",
    ] {
        send(
            &app,
            Method::POST,
            path,
            &c.token,
            &c.headers(),
            Some(json!({})),
            403,
        )
        .await;
    }
    for h in [
        ("x-beeftv-owner", "wrong"),
        ("x-beeftv-session", owner.as_str()),
        ("origin", "https://studio.example"),
        ("cookie", "dxtv_team_session=wrong"),
        ("x-beeftv-client", c.id.as_str()),
        ("x-beeftv-ui-session", ticket.as_str()),
    ] {
        send(
            &app,
            Method::GET,
            "/ops",
            &c.token,
            &[c.headers()[0], h],
            None,
            403,
        )
        .await;
    }
    send(&app, Method::GET, "/ops", &owner, &c.headers(), None, 403).await;
    let after = send(&app, Method::GET, "/agent-clients", &owner, &ui, None, 200).await;
    assert!(after["clients"][0]["lastUsedAt"].is_string());
    let remove = format!("/agent-clients/{}", c.id);
    assert_eq!(
        send(&app, Method::DELETE, &remove, &owner, &ui, None, 200).await["revoked"],
        true
    );
    c.get(&app, "/ops", 403).await;
    c.get(&app, "/assets", 403).await;
    send(&app, Method::DELETE, &remove, &owner, &ui, None, 404).await;
}

#[tokio::test]
async fn authorized_business_writes_are_bound_to_the_original_personal_workspace() {
    let (app, admin) = account_app().await;
    let member = register(&app, "agent-artist").await;
    let admin_ticket = ticket(&app, &admin).await;
    let member_ticket = ticket(&app, &member).await;
    let ui = [("x-beeftv-ui-session", member_ticket.as_str())];
    let owner = [("x-beeftv-ui-session", admin_ticket.as_str())];
    let identity = request(&app, Method::GET, "/api/workspace/bootstrap", &member, None)
        .await
        .1;
    let permission = format!(
        "/team/account/system-permissions/{}",
        identity["data"]["user"]["id"].as_str().unwrap()
    );
    send(&app, Method::GET, "/agent-clients", &member, &ui, None, 403).await;
    send(
        &app,
        Method::PUT,
        &permission,
        &admin,
        &[],
        Some(json!({"permissions":["agents"]})),
        200,
    )
    .await;
    send(
        &app,
        Method::GET,
        "/agent-clients",
        &member,
        &owner,
        None,
        403,
    )
    .await;
    let c = grant(
        &app,
        &member,
        &member_ticket,
        json!({"kind":"cursor","mode":"read-write"}),
    )
    .await;
    let listing = send(
        &app,
        Method::GET,
        "/agent-clients",
        &admin,
        &owner,
        None,
        200,
    )
    .await;
    assert_eq!(listing["clients"], json!([]));
    send(
        &app,
        Method::DELETE,
        &format!("/agent-clients/{}", c.id),
        &admin,
        &owner,
        None,
        404,
    )
    .await;
    let tools = c.get(&app, "/business/tools", 200).await;
    let tools = tools["tools"].as_array().unwrap();
    let mut ids = HashSet::new();
    assert!(tools.iter().all(|v| ids.insert(v["id"].as_str().unwrap())));
    assert!(tools.iter().any(|v| v["id"] == "business_post_tasks"
        && v["submitsGeneration"] == true
        && v["cost"] == "selected-channel"));
    let body = Some(json!({"kind":"image","title":"private art"}));
    send(
        &app,
        Method::POST,
        "/assets",
        &c.token,
        &c.headers(),
        body.clone(),
        400,
    )
    .await;
    let header = [
        c.headers()[0],
        ("x-idempotency-key", "client-operation-001"),
    ];
    let saved = send(&app, Method::POST, "/assets", &c.token, &header, body, 200).await;
    let path = format!("/assets/{}", saved["id"].as_str().unwrap());
    assert_eq!(
        c.get(&app, &path, 200).await["asset"]["title"],
        "private art"
    );
    send(&app, Method::GET, &path, &member, &[], None, 200).await;
    send(&app, Method::GET, &path, &admin, &[], None, 404).await;
    let ask = grant(
        &app,
        &member,
        &member_ticket,
        json!({"kind":"other","mode":"read-write","approvalMode":"ask"}),
    )
    .await;
    let filtered = ask.get(&app, "/business/tools", 200).await;
    assert!(
        filtered["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["submitsGeneration"] != true)
    );
    send(
        &app,
        Method::POST,
        "/tasks",
        &ask.token,
        &[ask.headers()[0], header[1]],
        Some(json!({})),
        403,
    )
    .await;
    send(
        &app,
        Method::PUT,
        &permission,
        &admin,
        &[],
        Some(json!({"permissions":[]})),
        200,
    )
    .await;
    c.get(&app, &path, 403).await;
    ask.get(&app, "/business/tools", 403).await;
}
