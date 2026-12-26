#[allow(dead_code)]
mod support;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Method, Request},
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::{account_app, register, request};
use tower::ServiceExt;

async fn send(
    app: &Router,
    account: &str,
    ui: &str,
    path: &str,
    body: Option<Value>,
    want: u16,
) -> Value {
    let mut req = Request::builder()
        .uri(format!("/api{path}"))
        .method(if body.is_some() {
            Method::POST
        } else {
            Method::GET
        })
        .header("Authorization", format!("Bearer {account}"))
        .header("Content-Type", "application/json");
    if !ui.is_empty() {
        req = req.header("X-Beeftv-Ui-Session", ui)
    }
    let res = app
        .clone()
        .oneshot(
            req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_default())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let raw = to_bytes(res.into_body(), 4 << 20).await.unwrap();
    assert_eq!(
        status.as_u16(),
        want,
        "{path}: {}",
        String::from_utf8_lossy(&raw)
    );
    if want == 200 && path == "/assistant/chat" {
        let lines: Vec<Value> = std::str::from_utf8(&raw)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.first().unwrap()["type"], "session");
        let last = lines.last().unwrap();
        assert_eq!(last["type"], "turn_end");
        assert!(last["error"].is_null(), "{last}");
        return last.clone();
    }
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["code"] == 0, want == 200, "{path}: {v}");
    v["data"].clone()
}
async fn grant(app: &Router, user: &str) -> String {
    send(app, user, "", "/assistant/ui-session", Some(json!({})), 200).await["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn site_login_ui_ticket_and_host_identity_are_separate() {
    let (app, owner) = account_app().await;
    let second = register(&app, "second-reader").await;
    let ui = grant(&app, &owner).await;
    let theirs = grant(&app, &second).await;
    for (account, key) in [
        (&owner, ""),
        (&owner, theirs.as_str()),
        (&second, ui.as_str()),
        (&owner, "not-issued"),
    ] {
        send(&app, account, key, "/assistant/tools", None, 403).await;
    }
    let methods = send(&app, &owner, &ui, "/assistant/tools", None, 200).await;
    assert!(
        methods["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["access"] == "proposal_required")
    );
    send(
        &app,
        &owner,
        &ui,
        "/assistant/runtime/turns",
        Some(json!({})),
        403,
    )
    .await;
    send(
        &app,
        &owner,
        &ui,
        "/assistant/runtime/continuations/not-real/verify",
        Some(json!({})),
        403,
    )
    .await;
    let staged = send(&app, &owner, &ui, "/assistant/status", None, 200).await;
    let restarted = send(
        &app,
        &owner,
        &ui,
        "/assistant/host/restart",
        Some(json!({})),
        200,
    )
    .await;
    assert!(restarted["generation"].as_u64() > staged["generation"].as_u64());
    for (key, val) in [
        ("origin", "https://untrusted.invalid"),
        ("x-beeftv-client", "device"),
        ("x-beeftv-agent-token", "unregistered"),
    ] {
        let req = Request::post("/api/assistant/ui-session")
            .header("host", "workbench.local")
            .header("x-beeftv-session", &owner)
            .header(key, val)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status().as_u16(),
            403
        );
    }
}

#[derive(Clone)]
struct Counts {
    model: Arc<AtomicUsize>,
    images: Arc<AtomicUsize>,
}
fn tool(id: &str, name: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}})
}
async fn fixture() -> (Router, String, String, Counts, tokio::task::JoinHandle<()>) {
    let (app, user) = account_app().await;
    let ui = grant(&app, &user).await;
    let counts = Counts {
        model: Arc::default(),
        images: Arc::default(),
    };
    let draw = counts.images.clone();
    let chat = counts.model.clone();
    let upstream=Router::new().route("/v1/chat/completions",post(move|Json(v):Json<Value>|async move{
        chat.fetch_add(1,Ordering::SeqCst);
        let messages=v["messages"].as_array().unwrap();
        let user=messages.iter().rfind(|m|m["role"]=="user").unwrap()["content"].as_str().unwrap();
        let after=messages.last().unwrap()["role"]=="tool";
        let mut calls=Vec::new();
        let mut reply="完成";
        if !after && user=="报价"{
            calls.push(tool("plan","update_plan",json!({"items":[{"id":"first","title":"雨景","status":"needs_user"}]})));
            calls.push(tool("price","canvas_generation_propose",json!({"kind":"image","nodeIds":["rain"]})));
        }else if !after&&user=="新增"{
            calls.push(tool("add","canvas_nodes_create",json!({"expectedRevision":1,"nodes":[{"type":"image","title":"镜头","prompt":"夜雨"}]})));
        }else if user.starts_with("【自动继续】"){
            assert!(user.contains("succeeded"));reply="产物已核对";
        }else if user=="只读"{
            assert!(!v["tools"].as_array().unwrap().iter().any(|t|t["function"]["name"]=="canvas_nodes_create"));
        }
        Json(json!({"choices":[{"message":{"role":"assistant","content":if calls.is_empty(){reply}else{""},"tool_calls":calls}}]}))
    })).route("/v1/images/generations",post(move|Json(v):Json<Value>|async move{
        draw.fetch_add(1,Ordering::SeqCst);
        assert_eq!(v["model"],"draw");
        let mut bytes=std::io::Cursor::new(vec![]);
        image::DynamicImage::new_rgb8(16,8).write_to(&mut bytes,image::ImageFormat::Png).unwrap();
        Json(json!({"data":[{"b64_json":STANDARD.encode(bytes.into_inner())}]}))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (_, prev) = request(
        &app,
        Method::GET,
        "/api/workspace/model-config",
        &user,
        None,
    )
    .await;
    let config = json!({"textModel":"qa::story","imageModel":"qa::draw","channels":[{"id":"qa","baseUrl":base,
        "enabled":true,"models":["story","draw"],"modelProfiles":[{"model":"story","capability":"text","protocol":"chat-completion"},
        {"model":"draw","capability":"image","protocol":"openai-image"}]}]});
    let (status, response) = request(
        &app,
        Method::PUT,
        "/api/workspace/model-config",
        &user,
        Some(json!({"expectedRevision":prev["data"]["revision"],"config":config})),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{response}");
    let data = json!({"project":{"title":"测试","revision":0,"nodes":[{"id":"rain","title":"雨","type":"image","metadata":{"prompt":"小雨","model":"qa::draw"}}],"connections":[]}});
    let (status, response) = request(
        &app,
        Method::PUT,
        "/api/canvas-projects/demo",
        &user,
        Some(data),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{response}");
    (app, user, ui, counts, handle)
}

#[tokio::test]
async fn canvas_changes_are_real_scoped_and_reversible_once() {
    let (app, user, ui, counts, handle) = fixture().await;
    let call = |url: &str, data, status| {
        let url = url.to_owned();
        let (app, user, ui) = (&app, &user, &ui);
        async move { send(app, user, ui, &url, data, status).await }
    };
    let args =
        json!({"canvasId":"demo","message":"新增","requestId":"turn-1","permissionMode":"canvas"});
    let turn = call("/assistant/chat", Some(args.clone()), 200).await;
    assert_eq!(
        turn["change"]["createdNodeIds"].as_array().map(Vec::len),
        Some(1),
        "{turn}"
    );
    let replay = call("/assistant/chat", Some(args), 200).await;
    assert_eq!(replay["turnId"], turn["turnId"]);
    assert_eq!(counts.model.load(Ordering::SeqCst), 2);
    let current = call("/canvas-projects/demo", None, 200).await;
    assert_eq!(current["project"]["nodes"].as_array().unwrap().len(), 2);
    let url = format!("/assistant/turns/{}/undo", turn["turnId"].as_str().unwrap());
    let first = call(&url, Some(json!({"canvasId":"demo"})), 200).await;
    let again = call(&url, Some(json!({"canvasId":"demo"})), 200).await;
    assert_eq!(again, first);
    let after = call("/canvas-projects/demo", None, 200).await;
    assert_eq!(after["project"]["nodes"].as_array().unwrap().len(), 1);
    let read = call(
        "/assistant/chat",
        Some(json!({"canvasId":"demo","message":"只读","permissionMode":"read-only"})),
        200,
    )
    .await;
    assert!(read["change"].is_null());
    handle.abort()
}
#[tokio::test]
async fn paid_target_waits_for_ui_confirmation_then_resumes_without_duplicate_charges() {
    let (app, user, ui, counts, handle) = fixture().await;
    let call = |url: &str, data, status| {
        let url = url.to_owned();
        let (app, user, ui) = (&app, &user, &ui);
        async move { send(app, user, ui, &url, data, status).await }
    };
    let turn = call(
        "/assistant/chat",
        Some(json!({"canvasId":"demo","message":"报价","requestId":"proposal-1"})),
        200,
    )
    .await;
    let first = &turn["proposals"][0];
    let proposal = first["proposalId"]
        .as_str()
        .unwrap_or_else(|| panic!("{turn}"));
    let tid = turn["turnId"].as_str().unwrap();
    let sid = turn["sessionId"].as_str().unwrap();
    let base = format!("/assistant/turns/{tid}/proposals/{proposal}");
    call(
        &format!("{base}/run"),
        Some(json!({"canvasId":"demo"})),
        200,
    )
    .await;
    let order = call("/assistant/generation-orders?canvasId=demo", None, 200).await;
    assert_eq!(order["orders"][0]["status"], "pending", "{order}");
    let arm = json!({"canvasId":"demo","sessionId":sid,"sourceTurnId":tid,"proposalId":proposal,"nodeIds":["rain"],"kind":"image"});
    let job = call("/assistant/continuations", Some(arm.clone()), 200).await;
    assert_eq!(
        call("/assistant/continuations", Some(arm), 200).await["id"],
        job["id"]
    );
    let manifest = format!(
        "/assistant/continuations/{}/manifest",
        job["id"].as_str().unwrap()
    );
    let mut body = json!({"sourceNodeId":"rain","submissions":[{"operationId":"untrusted","outputNodeIds":["rain"]}]});
    call(&manifest, Some(body.clone()), 400).await;
    body["submissions"][0]["operationId"] = json!(format!("proposal:{proposal}:rain"));
    for _ in 0..2 {
        call(&manifest, Some(body.clone()), 200).await;
    }
    assert_eq!(counts.images.load(Ordering::SeqCst), 0);
    let url = format!("{base}/production");
    let mut params =
        json!({"canvasId":"demo","kind":"image","nodeIds":["wrong"],"continuePlan":true});
    call(&url, Some(params.clone()), 409).await;
    params["nodeIds"] = json!(["rain"]);
    let receipt = call(&url, Some(params), 200).await;
    assert_eq!(receipt["continuationId"], job["id"]);
    let approve = format!("/assistant/generation-orders/{proposal}/approve");
    let again = call(&approve, Some(json!({})), 200).await;
    assert_eq!(receipt["taskIds"], again["taskIds"]);
    let path = format!("/assistant/history?canvasId=demo&sessionId={sid}");
    let history = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let h = call(&path, None, 200).await;
            if h["turns"].as_array().is_some_and(|v| v.len() >= 2) {
                break h;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    })
    .await
    .expect("no continuation");
    assert_eq!(history["plan"]["items"][0]["title"], "雨景");
    assert_eq!(history["turns"][1]["continuationId"], job["id"]);
    assert_eq!(history["turns"][1]["reply"], "产物已核对", "{history}");
    assert_eq!(history["turns"][0]["proposals"][0]["status"], "submitted");
    assert_eq!(counts.images.load(Ordering::SeqCst), 1);
    handle.abort()
}

#[tokio::test]
async fn newer_intent_revokes_delayed_confirmation_before_any_media_submission() {
    let (app, user, ui, counts, handle) = fixture().await;
    let base = json!({"canvasId":"demo","message":"报价","requestId":"stale-quote"});
    let proposal = send(&app, &user, &ui, "/assistant/chat", Some(base), 200).await;
    let t = proposal["turnId"].as_str().unwrap();
    let pid = proposal["proposals"][0]["proposalId"].as_str().unwrap();
    let sid = proposal["sessionId"].as_str().unwrap();
    let changed = json!({"canvasId":"demo","sessionId":sid,"message":"暂不制作","requestId":"change-of-plan"});
    send(&app, &user, &ui, "/assistant/chat", Some(changed), 200).await;
    let stale = json!({"canvasId":"demo","sessionId":sid,"sourceTurnId":t,"proposalId":pid,"kind":"image","nodeIds":["rain"]});
    send(
        &app,
        &user,
        &ui,
        "/assistant/continuations",
        Some(stale.clone()),
        409,
    )
    .await;
    send(
        &app,
        &user,
        &ui,
        &format!("/assistant/turns/{t}/proposals/{pid}/production"),
        Some(stale),
        409,
    )
    .await;
    send(
        &app,
        &user,
        &ui,
        &format!("/assistant/generation-orders/{pid}/approve"),
        Some(json!({})),
        409,
    )
    .await;
    let history = send(
        &app,
        &user,
        &ui,
        &format!("/assistant/history?canvasId=demo&sessionId={sid}"),
        None,
        200,
    )
    .await;
    assert_eq!(history["turns"][0]["proposalsInvalidated"], true);
    assert_eq!(history["turns"][0]["proposals"][0]["status"], "rejected");
    assert_eq!(counts.images.load(Ordering::SeqCst), 0);
    handle.abort();
}
