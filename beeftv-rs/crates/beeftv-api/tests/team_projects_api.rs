mod support;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use support::{account_app, create_team, request, team_app};
use tower::ServiceExt;
use zip::{ZipWriter, write::SimpleFileOptions};

async fn call(app: &Router, token: &str, method: Method, path: &str, body: Value) -> Value {
    let (status, result) =
        request(app, method, path, token, (!body.is_null()).then_some(body)).await;
    assert_eq!(status, StatusCode::OK, "{path} {result}");
    assert_eq!(result["code"], 0, "{path} {result}");
    result["data"].clone()
}

async fn get(app: &Router, token: &str, path: &str) -> Value {
    call(app, token, Method::GET, path, Value::Null).await
}

#[tokio::test]
async fn attached_project_and_character_keep_versions_and_reject_wrong_team() {
    let (app, account) = account_app().await;
    let owner = create_team(&app, &account, "风景").await;
    let outsider = create_team(&app, &account, "外部").await;
    let token = &owner;
    let p = call(
        &app,
        token,
        Method::POST,
        "/api/team/projects",
        json!({"name":"春天"}),
    )
    .await;
    let id = p["id"].as_str().unwrap();
    let base = format!("/api/team/projects/{id}");
    let detail = format!("{base}/canvas-detail?canvasId=doc");
    call(
        &app,
        token,
        Method::POST,
        "/api/team/canvases",
        json!({"document":{
            "id":"doc","title":"故事","revision":0,"nodes":[],"connections":[]
        }}),
    )
    .await;
    assert_eq!(
        request(&app, Method::GET, &detail, token, None).await.0,
        StatusCode::NOT_FOUND
    );
    call(
        &app,
        token,
        Method::PUT,
        "/api/team/canvases/doc/project",
        json!({"projectId":id,"revision":1}),
    )
    .await;
    let current = get(&app, token, &detail).await;
    assert_eq!(current["project"]["id"], id);
    assert_eq!(
        request(&app, Method::GET, &detail, &outsider, None).await.0,
        StatusCode::NOT_FOUND
    );
    let profile = json!({"title":"清淡","tags":["晨光"],"coverUrl":"https://example.invalid/image?q=private",
        "apiKey":"private","assets":[{"kind":"reference","referenceUrls":["https://example.invalid/thumb?key=private"]}]});
    let style = json!({"canvasId":"doc","revision":current["project"]["revision"],"stylePresetId":"spring","styleProfileJson":profile.to_string()});
    let path = format!("{base}/canvas-style");
    let saved = call(&app, token, Method::PATCH, &path, style.clone()).await;
    assert!(!saved.to_string().contains("private"));
    assert!(saved.to_string().contains("https://example.invalid/image"));
    assert_eq!(
        request(&app, Method::PATCH, &path, token, Some(style))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        get(&app, token, &detail).await["project"]["stylePresetId"],
        "spring"
    );

    let list = format!("{base}/characters");
    let first = call(
        &app,
        token,
        Method::POST,
        &list,
        json!({"canvasId":"doc","name":"妹妹","definition":{"appearance":"短发"}}),
    )
    .await;
    let path = format!("{list}/{}", first["asset"]["id"].as_str().unwrap());
    let v = first["character"]["versionId"].as_str().unwrap();
    let edit =
        json!({"canvasId":"doc","versionId":v,"name":"小雨","definition":{"appearance":"长发"}});
    let second = call(&app, token, Method::PATCH, &path, edit.clone()).await;
    assert_eq!(
        request(&app, Method::PATCH, &path, token, Some(edit))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let old = get(&app, token, &format!("{path}?canvasId=doc&versionId={v}")).await;
    assert_eq!(old["character"]["definition"]["appearance"], "短发");
    let voices = get(&app, token, &format!("{base}/voice-profiles?canvasId=doc")).await;
    let third=call(&app,token,Method::PUT,&format!("{path}/voice"),json!({
        "canvasId":"doc","versionId":second["character"]["versionId"],"voiceProfileId":voices["items"][0]["id"]
    })).await;
    assert_eq!(third["character"]["voiceStatus"], "ready");
    let unbind = format!(
        "{path}/voice?canvasId=doc&versionId={}",
        third["character"]["versionId"].as_str().unwrap()
    );
    let new = call(&app, token, Method::DELETE, &unbind, Value::Null).await;
    assert_eq!(new["character"]["voiceStatus"], "missing");
    assert_eq!(
        get(&app, token, &format!("{list}?canvasId=doc")).await["items"][0]["character"]["version"],
        4
    );
}

#[tokio::test]
async fn copy_uses_exact_source_versions_and_fresh_independent_drawing_ids() {
    let (app, token) = team_app().await;
    let t = &token;
    let meta = json!({"drawingId":"paint","drawingRevision":1,"drawingShapeCount":1,"drawingPageCount":1,
        "drawingEngine":"excalidraw","taskId":"old-task","chargeId":"old-charge"});
    call(
        &app,
        t,
        Method::POST,
        "/api/team/canvases",
        json!({"document":{"id":"c","revision":0,"title":"手绘",
        "nodes":[{"id":"n","type":"drawing","metadata":meta}],"connections":[],
        "chatSessions":[{"id":"old-chat","messages":[{"id":"old-message","content":"内容保留"}]}],
        "activeChatId":"old-chat"}}),
    )
    .await;
    let path = "/api/team/canvases/c/drawings/paint";
    let snapshot = json!({"elements":[{"id":"e","type":"line","points":[[0,0],[4,5]]}]});
    let body = json!({"drawing":{"drawingId":"paint","engine":"excalidraw","shapeCount":1,"pageCount":1,"revision":0,"snapshot":snapshot}});
    let original = call(&app, t, Method::PUT, path, body.clone()).await;
    assert_eq!(original["drawing"]["revision"], 1);
    assert_eq!(
        call(&app, t, Method::PUT, path, body.clone()).await,
        original
    );
    let mut body = body;
    body["drawing"]["snapshot"]["elements"][0]["id"] = json!("conflicting-edit");
    assert_eq!(
        request(&app, Method::PUT, path, t, Some(body)).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&app, Method::DELETE, path, t, None).await.0,
        StatusCode::CONFLICT
    );
    let op = "/api/team/canvas-copies/team-copy-test";
    assert_eq!(
        request(&app, Method::GET, op, t, None).await.0,
        StatusCode::NOT_FOUND
    );
    let intent = json!({"sourceCanvasId":"c","sourceRevision":1,"drawings":[{"drawingId":"paint","revision":1}]});
    let mut stale = intent.clone();
    stale["drawings"][0]["revision"] = json!(2);
    let (s, r) = request(&app, Method::POST, op, t, Some(stale.clone())).await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    assert_eq!(r["reason"], "team_canvas_copy_source_changed");
    let receipt = call(&app, t, Method::POST, op, intent.clone()).await;
    assert_eq!(
        receipt["requestHash"],
        hex::encode(Sha256::digest(intent.to_string()))
    );
    assert_eq!(call(&app, t, Method::POST, op, intent).await, receipt);
    assert_eq!(get(&app, t, op).await, receipt);
    assert_eq!(
        request(&app, Method::POST, op, t, Some(stale)).await.0,
        StatusCode::CONFLICT
    );
    let id = receipt["canvasId"].as_str().unwrap();
    let drawing = receipt["drawings"][0]["drawingId"].as_str().unwrap();
    assert_ne!(drawing, "paint");
    let canvas = get(&app, t, &format!("/api/team/canvases/{id}")).await;
    assert_eq!(canvas["nodes"][0]["metadata"]["drawingId"], drawing);
    assert!(!canvas.to_string().contains("old-"));
    assert_eq!(
        canvas["chatSessions"][0]["messages"][0]["content"],
        "内容保留"
    );
    assert_eq!(canvas["chatSessions"][0]["id"], canvas["activeChatId"]);
    let copied = get(
        &app,
        t,
        &format!("/api/team/canvases/{id}/drawings/{drawing}"),
    )
    .await;
    assert_eq!(copied["drawing"]["snapshot"], snapshot);
    assert_eq!(get(&app, t, path).await, original);
}

fn archive(extra: Option<&str>, bad_edge: bool) -> Vec<u8> {
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(3, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut file = |name: &str, data: &[u8]| {
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(data).unwrap();
    };
    let source = json!({"storageKey":"resource:original","path":"projects/c/picture.png","mimeType":"image/png","bytes":png.len()});
    let drawing = json!({"version":2,"engine":"excalidraw","drawingId":"old-drawing","revision":2,
        "shapeCount":1,"pageCount":1,"snapshot":{"elements":[{"type":"rectangle","id":"line"}]},
        "previewPath":"projects/c/preview.png","generationRender":{"path":"projects/c/render.png",
           "pageId":"single","width":3,"height":2,"mimeType":"image/png","background":"white"}});
    let data = json!({"app":"infinite-canvas","version":4,"projects":[{
        "project":{"id":"old","title":"导入测试","nodes":[
            {"id":"a","type":"text","metadata":{"content":"人物 @[asset:old-asset]"}},
            {"id":"b","type":"image","metadata":{"assetId":"old-asset","storageKey":"resource:original"}},
            {"id":"d","type":"drawing","metadata":{"drawingId":"old-drawing","drawingRevision":2,"drawingShapeCount":1,"drawingPageCount":1}}
        ],"connections":[{"id":"c1","fromNodeId":"a","toNodeId":if bad_edge{"wrong"}else{"b"}}]},
        "files":[source],"drawingDocuments":[drawing]
    }]});
    let assets = json!({"version":1,"assets":[{"files":[source],"document":{"id":"old-asset","kind":"image","title":"人物",
        "teamRevision":"a".repeat(64),"data":{"storageKey":"resource:original","width":3,"height":2,"durationMs":0,"mimeType":"image/png","bytes":png.len()}}}]});
    file("projects.json", data.to_string().as_bytes());
    file("team-assets.json", assets.to_string().as_bytes());
    file(
        "projects/c/drawings/old.json",
        drawing.to_string().as_bytes(),
    );
    for path in [
        "projects/c/picture.png",
        "projects/c/preview.png",
        "projects/c/render.png",
    ] {
        file(path, &png);
    }
    if let Some(other) = extra {
        file(other, b"x");
    }
    writer.finish().unwrap().into_inner()
}

async fn submit(app: &Router, t: &str, op: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::post(op)
        .header("authorization", format!("Bearer {t}"))
        .header("content-type", "application/zip")
        .body(Body::from(bytes))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn v4_zip_import_rolls_back_invalid_graphs_and_replays_one_receipt_for_parallel_submissions()
{
    let (app, token) = team_app().await;
    let t = &token;
    let op = "/api/team/canvas-imports/canvas-import:job";
    for bytes in [
        archive(Some("../bad"), false),
        archive(None, true),
        archive(Some("unknown"), false),
    ] {
        let (status, r) = submit(&app, t, op, bytes).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{r}");
    }
    assert_eq!(
        request(&app, Method::GET, op, t, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(get(&app, t, "/api/team/canvases").await, json!([]));
    let raw = archive(None, false);
    let (a, b) = tokio::join!(submit(&app, t, op, raw.clone()), submit(&app, t, op, raw));
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_eq!(b.0, StatusCode::OK, "{}", b.1);
    assert_eq!(a.1["data"], b.1["data"]);
    let receipt = get(&app, t, op).await;
    assert_eq!(receipt, a.1["data"]);
    assert_eq!(receipt["status"], "committed");
    assert_eq!(receipt["hasStaging"], false);
    assert_eq!(receipt["resourceIds"].as_array().unwrap().len(), 3);
    assert_eq!(receipt["assetIds"].as_array().unwrap().len(), 1);
    assert_eq!(
        get(&app, t, "/api/team/canvases")
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        submit(&app, t, op, archive(None, true)).await.0,
        StatusCode::CONFLICT
    );
    let id = receipt["projectIds"][0].as_str().unwrap();
    let canvas = get(&app, t, &format!("/api/team/canvases/{id}")).await;
    let asset = receipt["assetIds"][0].as_str().unwrap();
    assert_eq!(
        canvas["nodes"][0]["metadata"]["content"],
        format!("人物 @[asset:{asset}]")
    );
    let key = &canvas["nodes"][1]["metadata"]["storageKey"];
    assert_eq!(
        *key,
        format!("resource:{}", receipt["resourceIds"][0].as_str().unwrap())
    );
    assert_eq!(canvas["nodes"][1]["metadata"]["assetId"], asset);
    let drawing = canvas["nodes"][2]["metadata"]["drawingId"]
        .as_str()
        .unwrap();
    assert_ne!(drawing, "old-drawing");
    let row = get(
        &app,
        t,
        &format!("/api/team/canvases/{id}/drawings/{drawing}"),
    )
    .await;
    assert_eq!(row["drawing"]["revision"], 1);
    assert_eq!(
        row["drawing"]["render"]["resourceId"],
        receipt["resourceIds"][2]
    );
    assert_eq!(
        row["drawing"]["snapshot"]["elements"][0]["type"],
        "rectangle"
    );
    let mut revised = row.clone();
    revised["drawing"].as_object_mut().unwrap().remove("render");
    let saved = call(
        &app,
        t,
        Method::PUT,
        &format!("/api/team/canvases/{id}/drawings/{drawing}"),
        revised,
    )
    .await;
    assert_eq!(saved["drawing"]["revision"], 2);
    assert_eq!(saved["drawing"]["render"], row["drawing"]["render"]);
    let req = Request::get(canvas["nodes"][1]["metadata"]["content"].as_str().unwrap())
        .header("authorization", format!("Bearer {t}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        to_bytes(resp.into_body(), 1024)
            .await
            .unwrap()
            .starts_with(b"\x89PNG")
    );
}
