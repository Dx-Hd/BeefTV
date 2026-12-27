mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use serde_json::{Value, json};
use support::{request, team_app};

const CANVAS: &str = "/api/team/canvases/team-doc";
const PROJECTS: &str = "/api/team/projects";

async fn create(app: &Router, token: &str) {
    let body = json!({"document": {
        "id": "team-doc", "title": "原分镜", "revision": 0,
        "nodes": [{"id": "n1", "type": "text", "title":"分镜","position":{"x":-21,"y":84},"width":300,"height":205,"metadata": {"content": "第一镜"}}],
        "connections": [], "timeline": {"tracks": [{"id": "t1"}]},
        "directorScenes": [{"name":"门口"}], "unknownField": {"keep": true}
    }});
    let (status, saved) = request(app, Method::POST, "/api/team/canvases", token, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["data"]["revision"], 1);
}

async fn get(app: &Router, token: &str, path: &str) -> Value {
    let (status, response) = request(app, Method::GET, path, token, None).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response["data"].clone()
}

#[tokio::test]
async fn team_deltas_bind_receipts_to_the_member_preserve_unedited_content_and_reject_missing_resources()
 {
    let (app, account) = support::account_app().await;
    let first = support::create_team(&app, &account, "editors").await;
    let second = support::create_team(&app, &account, "elsewhere").await;
    create(&app, &first).await;
    let change = json!({"opId":"team-patch-1","expectedRevision":1,"delta":{
        "nodes":{"upsert":[{"id":"n2","type":"text","metadata":{"content":"第二镜"}}]},
        "connections":{"upsert":[{"id":"link","fromNodeId":"n1","toNodeId":"n2"}]},
        "set":{"title":"两个镜头"}
    }});
    let apply = |doc: Value| request(&app, Method::PATCH, CANVAS, &first, Some(doc));
    assert_eq!(
        request(&app, Method::PATCH, CANVAS, &second, Some(change.clone()))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (a, b) = tokio::join!(apply(change.clone()), apply(change.clone()));
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK), "{a:?} {b:?}");
    assert_ne!(a.1["data"]["replayed"], b.1["data"]["replayed"]);
    assert_eq!(a.1["data"]["revision"], 2);
    assert_eq!(a.1["data"]["result"], b.1["data"]["result"]);
    let saved = get(&app, &first, CANVAS).await;
    assert_eq!(saved["title"], "两个镜头");
    assert_eq!(saved["timeline"]["tracks"][0]["id"], "t1");
    assert_eq!(saved["nodes"][0]["metadata"]["content"], "第一镜");
    assert_eq!(saved["nodes"][1]["metadata"]["content"], "第二镜");
    assert_eq!(saved["connections"][0]["toNodeId"], "n2");
    assert_eq!(saved["unknownField"]["keep"], true);
    let mut different = change.clone();
    different["delta"]["set"]["title"] = json!("collision");
    assert_eq!(apply(different).await.0, StatusCode::CONFLICT);
    let mut stale = change;
    stale["opId"] = json!("old-different");
    assert_eq!(apply(stale).await.1["reason"], "stale_revision");
    let denied =
        |delta: Value| apply(json!({"opId":"bad-commit","expectedRevision":2,"delta":delta}));
    assert_eq!(
        denied(json!({"set":{"projectId":"x"}})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(denied(json!({"nodes":{"upsert":[{"id":"n1","type":"image","metadata":{"storageKey":"resource:wrong-team"}}]}})).await.0,StatusCode::CONFLICT);
    assert_eq!(saved, get(&app, &first, CANVAS).await);
    let list = get(&app, &first, "/api/team/canvases").await;
    assert_eq!(list[0]["nodeCount"], 2);
    assert!(!list.to_string().contains("第二镜"));
    let history = get(&app, &first, &format!("{CANVAS}/history")).await;
    assert_eq!(history["snapshots"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn competing_saves_keep_partial_fields_and_restore_is_reversible() {
    let (app, token) = team_app().await;
    create(&app, &token).await;
    let edit = |name: &str| {
        request(
            &app,
            Method::PUT,
            CANVAS,
            &token,
            Some(json!({"revision":1,"document":{"title":name}})),
        )
    };
    let (a, b) = tokio::join!(edit("第二镜"), edit("第三镜"));
    let (accepted, rejected) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
    assert_eq!(rejected.0, StatusCode::CONFLICT, "{}", rejected.1);
    assert_eq!(rejected.1["reason"], "stale_revision");
    let saved = &accepted.1["data"]["document"];
    assert_eq!(saved["revision"], 2);
    assert_eq!(*saved, get(&app, &token, CANVAS).await);
    assert_eq!(saved["nodes"][0]["metadata"]["content"], "第一镜");
    assert_eq!(saved["timeline"]["tracks"][0]["id"], "t1");
    assert_eq!(saved["directorScenes"][0]["name"], "门口");
    assert_eq!(saved["unknownField"]["keep"], true);
    let history = format!("{CANVAS}/history");
    let list = get(&app, &token, &history).await;
    assert_eq!(list["currentRevision"], 2);
    assert_eq!(list["snapshots"].as_array().unwrap().len(), 1);
    let preview = format!("{history}/{}", list["snapshots"][0]["id"].as_str().unwrap());
    assert_eq!(
        get(&app, &token, &preview).await["project"]["title"],
        "原分镜"
    );
    let url = format!("{preview}/restore");
    let restore = |version: i64| {
        request(
            &app,
            Method::POST,
            &url,
            &token,
            Some(json!({"revision":version})),
        )
    };
    assert_eq!(restore(1).await.0, StatusCode::CONFLICT);
    let (status, restored) = restore(2).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["data"]["project"]["revision"], 3);
    assert_eq!(get(&app, &token, CANVAS).await["title"], "原分镜");
    let backup = get(&app, &token, &history).await;
    assert_eq!(backup["snapshots"][0]["reason"], "before_restore");
    assert_eq!(backup["snapshots"][0]["title"], saved["title"]);
}

#[tokio::test]
async fn project_changes_check_versions_and_deletion_preserves_canvas() {
    let (app, token) = team_app().await;
    create(&app, &token).await;
    let (status, project) = request(
        &app,
        Method::POST,
        PROJECTS,
        &token,
        Some(json!({"name":"分镜项目"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let id = project["data"]["id"].as_str().unwrap();
    let url = format!("{CANVAS}/project");
    let assign = |project_id: &str| {
        request(
            &app,
            Method::PUT,
            &url,
            &token,
            Some(json!({"revision":1, "projectId":project_id})),
        )
    };
    assert_eq!(assign("absent").await.0, StatusCode::NOT_FOUND);
    assert_eq!(assign(id).await.0, StatusCode::OK);
    assert_eq!(assign("").await.0, StatusCode::CONFLICT);
    assert_eq!(get(&app, &token, CANVAS).await["projectId"], id);
    let projects = get(&app, &token, PROJECTS).await;
    assert_eq!(projects[0]["canvasCount"], 1);
    assert_eq!(projects[0]["revision"], 2);
    let stale = format!("{PROJECTS}/{id}?revision=1");
    assert_eq!(
        request(&app, Method::DELETE, &stale, &token, None).await.0,
        StatusCode::CONFLICT
    );
    let valid = format!("{PROJECTS}/{id}?revision=2");
    assert_eq!(
        request(&app, Method::DELETE, &valid, &token, None).await.0,
        StatusCode::OK
    );
    let detached = get(&app, &token, CANVAS).await;
    assert!(detached["projectId"].is_null());
    assert_eq!(detached["revision"], 3);
    assert_eq!(detached["nodes"][0]["id"], "n1");
    let stale = format!("{CANVAS}?revision=2");
    assert_eq!(
        request(&app, Method::DELETE, &stale, &token, None).await.0,
        StatusCode::CONFLICT
    );
    let valid = format!("{CANVAS}?revision=3");
    assert_eq!(
        request(&app, Method::DELETE, &valid, &token, None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, Method::GET, CANVAS, &token, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn team_scopes_do_not_share_canvases_or_allow_unowned_references() {
    let (app, account) = support::account_app().await;
    let first = support::create_team(&app, &account, "第一组").await;
    let second = support::create_team(&app, &account, "第二组").await;
    create(&app, &first).await;
    let list = get(&app, &first, "/api/team/canvases").await;
    assert_eq!(list[0]["nodes"][0]["id"], "n1");
    let card = &list[0]["nodes"][0];
    assert_eq!(card["position"], json!({"x":-21,"y":84}));
    assert_eq!(card["title"], "分镜");
    assert_eq!(card["width"], 300);
    assert_eq!(card["height"], 205);
    assert!(card["metadata"].get("content").is_none());
    assert_eq!(get(&app, &second, "/api/team/canvases").await, json!([]));
    assert_eq!(
        request(&app, Method::GET, CANVAS, &second, None).await.0,
        StatusCode::NOT_FOUND
    );
    let missing = json!({"revision":1, "document":{"nodes":[{
        "id":"i", "type":"image", "metadata":{"storageKey":"resource:unknown"}
    }]}});
    let (status, _) = request(&app, Method::PUT, CANVAS, &first, Some(missing)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(get(&app, &first, CANVAS).await["revision"], 1);
}
