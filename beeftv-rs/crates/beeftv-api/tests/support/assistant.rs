use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderValue, Request},
    middleware::{Next, from_fn},
};
use serde_json::Value;
use std::{net::SocketAddr, path::Path};
use tower::ServiceExt;

fn local(req: &mut Request<Body>, owner: &HeaderValue) {
    req.extensions_mut()
        .insert(ConnectInfo("127.0.0.1:8111".parse::<SocketAddr>().unwrap()));
    req.headers_mut()
        .insert("host", HeaderValue::from_static("127.0.0.1:8080"));
    req.headers_mut().insert("x-beeftv-owner", owner.clone());
}

pub async fn authenticated(app: Router, dir: &Path, site: Option<(&str, &str)>) -> Router {
    beeftv_ops::ensure_owner_token(dir).unwrap();
    let owner: HeaderValue = std::fs::read_to_string(dir.join("agent_owner_token"))
        .unwrap()
        .parse()
        .unwrap();
    let mut req = Request::post("/api/assistant/ui-session")
        .body(Body::empty())
        .unwrap();
    if let Some((cookie, account)) = site {
        req.headers_mut().insert("cookie", cookie.parse().unwrap());
        req.headers_mut()
            .insert("x-dxtv-personal-account", account.parse().unwrap());
    } else {
        local(&mut req, &owner)
    }
    let res = app.clone().oneshot(req).await.unwrap();
    let grant: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(grant["code"], 0, "{}", grant["msg"]);
    let token: HeaderValue = grant["data"]["token"].as_str().unwrap().parse().unwrap();
    app.layer(from_fn(move |mut req: Request<Body>, next: Next| {
        if req.uri().path() == "/api/assistant/ui-session" {
            local(&mut req, &owner);
        } else if req.uri().path().starts_with("/api/assistant/") {
            req.headers_mut()
                .insert("x-beeftv-ui-session", token.clone());
        }
        async move { next.run(req).await }
    }))
}
