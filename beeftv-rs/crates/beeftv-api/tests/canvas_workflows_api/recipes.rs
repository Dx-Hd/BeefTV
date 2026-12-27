use super::*;
use axum::Json;
use beeftv_core::model_config;
use std::sync::{Arc, Mutex};

async fn call(app: &Router, m: Method, url: &str, v: Option<Value>) -> Value {
    let (status, res) = send_json(app, m, url, v).await;
    assert_eq!(status, StatusCode::OK, "{url} {res}");
    assert_eq!(res["code"], 0);
    res["data"].clone()
}
pub(super) async fn create(app: &Router, definition: Value) -> Value {
    call(
        app,
        Method::POST,
        "/api/canvas-workflows",
        Some(json!({"name":"流程","definition":definition})),
    )
    .await
}
pub(super) async fn run(app: &Router, wf: &Value) -> Value {
    let url = format!("/api/canvas-workflows/{}/runs", wf["id"].as_str().unwrap());
    let result=call(app,Method::POST,&url,Some(json!({"templateRevision":wf["revision"],"clientOperationId":"workflow-run-original","inputs":{}}))).await;
    let done = wait_for_run(app, &json!({"data":result})).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let replay=call(app,Method::POST,&url,Some(json!({"templateRevision":wf["revision"],"clientOperationId":"workflow-run-original","inputs":{}}))).await;
    assert_eq!(replay["id"], done["id"]);
    done
}
fn op(id: &str, kind: &str, cfg: Value) -> Value {
    json!({"id":id,"mediaType":kind,"role":"operation","operationId":id,"operationVersion":1,"config":cfg})
}
pub(super) async fn png(db: &Database, user: &str, id: &str) {
    let mut buffer = std::io::Cursor::new(vec![]);
    image::DynamicImage::new_rgb8(120, 80)
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    let store = LocalResourceStore::from_data_dir(db.data_dir());
    let data = store
        .put_bytes(user, id, None, Some("image/png"), &buffer.into_inner())
        .await
        .unwrap();
    repo::create_resource(
        db.pool(),
        user,
        repo::CreateResourceInput {
            id: Some(id.into()),
            kind: "image".into(),
            provider: "local".into(),
            object_key: data.object_key,
            public_url: String::new(),
            mime_type: data.mime_type,
            size: data.size,
            width: 120,
            height: 80,
            duration_ms: 0,
            etag: data.etag,
        },
    )
    .await
    .unwrap();
}
pub(super) async fn resource(
    db: &Database,
    user: &str,
    out: &Value,
) -> beeftv_db::models::ResourceRow {
    repo::get_resource(db.pool(), user, out["resourceId"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap()
}
fn items<'a>(op: &'a Value, id: &str) -> &'a Value {
    &op["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == id)
        .unwrap()["fields"][0]["options"]
}
pub(super) async fn validate(app: &Router, v: Value) -> StatusCode {
    send_json(
        app,
        Method::POST,
        "/api/canvas-workflows/validate",
        Some(json!({"definition":v})),
    )
    .await
    .0
}

#[tokio::test]
async fn personal_catalog_crop_resize_and_vision_are_wired_to_the_same_request() {
    let (app, db, user) = setup_app().await;
    png(&db, &user, "source-image").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let requests = calls.clone();
    let mock=Router::new().fallback(move |Json(request):Json<Value>|{
        requests.lock().unwrap().push(request);
        async{Json(json!({"choices":[{"index":0,"message":{"role":"assistant","content":"取景结果"}}]}))}
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, mock).await.unwrap();
    });
    model_config::save(db.data_dir(),json!({"channels":[
        {"id":"a","baseUrl":base,"apiKey":"private-credential","models":["draw","reader","text","video","hidden"],"modelProfiles":[
            {"model":"reader","capability":"text","protocol":"chat-completion","capabilityConfig":{"text":{"references":{"maxImages":1}}}},
            {"model":"text","capability":"text","protocol":"chat-completion","capabilityConfig":{"text":{"references":{"maxImages":0}}}},
            {"model":"draw","capability":"image","protocol":"openai-image"},
            {"model":"video","capability":"video","protocol":"openai-videos","capabilityConfig":{"video":{"defaultRatio":"16:9","resolutions":["720p"],"extra":"private-credential"}}},
            {"model":"hidden","enabled":false,"capability":"image","protocol":"openai-image"}]},
        {"id":"b","enabled":false,"baseUrl":base,"models":["draw"],"interfaceType":"openai-image"}]}),1).unwrap();
    let ops = call(&app, Method::GET, "/api/canvas-workflow-operations", None).await;
    assert!(!ops.to_string().contains("private-credential"));
    for key in [
        "image.crop",
        "image.resize",
        "image.describe",
        "image.ai-upscale",
        "video.crop",
        "video.frame",
        "video.audio",
        "video.ai-upscale",
    ] {
        assert!(
            ops["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["id"] == key)
        );
    }
    assert_eq!(items(&ops, "generate.image").as_array().unwrap().len(), 1);
    assert_eq!(
        items(&ops, "generate.video")[0]["capabilities"]["video"]["defaultRatio"],
        "16:9"
    );
    assert_eq!(items(&ops, "image.describe").as_array().unwrap().len(), 1);
    assert_eq!(items(&ops, "image.describe")[0]["value"], "a::reader");
    let graph = json!({"nodes":[{"id":"source","role":"constant","mediaType":"image","resourceId":"source-image"},
         op("image.crop","image",json!({"x":0.25,"y":0,"width":0.5,"height":1})),
         op("image.resize","image",json!({"longEdge":40,"algorithm":"nearest"})),
         op("image.describe","text",json!({"modelOption":"a::reader"}))],
         "edges":[{"fromNodeId":"source","toNodeId":"image.crop"},{"fromNodeId":"image.crop","toNodeId":"image.resize"},
            {"fromNodeId":"image.resize","toNodeId":"image.describe"}],
         "outputNodeIds":["image.resize","image.describe"]});
    for (i, key, value) in [
        (1, "operationId", json!("unregistered")),
        (1, "operationVersion", json!(2)),
        (2, "mediaType", json!("audio")),
        (3, "mediaType", json!("video")),
    ] {
        let mut bad = graph.clone();
        bad["nodes"][i][key] = value;
        assert_eq!(validate(&app, bad).await, 400);
    }
    for (i, key, value) in [
        (1, "width", json!(1.0)),
        (2, "longEdge", json!(20.5)),
        (2, "extra", json!("bad")),
        (3, "modelOption", json!("a::text")),
    ] {
        let mut bad = graph.clone();
        bad["nodes"][i]["config"][key] = value;
        assert_eq!(validate(&app, bad).await, 400);
    }
    let wf = create(&app, graph).await;
    let editor = call(
        &app,
        Method::GET,
        &format!(
            "/api/canvas-workflows/{}/editor",
            wf["id"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(ops["operations"], editor["operations"]);
    let done = run(&app, &wf).await;
    assert_eq!(done["outputs"][1]["text"], "取景结果");
    let row = resource(&db, &user, &done["outputs"][0]).await;
    assert_eq!((row.width, row.height), (30, 40));
    let file = LocalResourceStore::from_data_dir(db.data_dir())
        .resolve_path(&row.object_key)
        .unwrap();
    assert_eq!(image::image_dimensions(file).unwrap(), (30, 40));
    let req = calls.lock().unwrap().clone();
    assert_eq!(req.len(), 1);
    assert_eq!(req[0]["model"], "reader");
    assert!(req[0].to_string().contains("data:image/png;base64,"));
    server.abort();
}

#[tokio::test]
async fn crop_frame_and_extract_audio_commit_real_media() {
    use beeftv_media::ffmpeg::{resolve_ffmpeg, resolve_ffprobe};
    if resolve_ffmpeg().is_err() || resolve_ffprobe().is_err() {
        return;
    }
    let (app, db, user) = setup_app().await;
    let clip = sample_clip(&db, &user, "clip", true).await;
    let graph = json!({"nodes":[{"id":"source","role":"constant","mediaType":"video","resourceId":clip},
         op("video.crop","video",json!({"x":0.5,"width":0.5,"height":1})),
         op("video.frame","image",json!({"seconds":0.25})),
         op("video.audio","audio",json!({}))],
         "edges":[{"fromNodeId":"source","toNodeId":"video.crop"},{"fromNodeId":"video.crop","toNodeId":"video.frame"},
             {"fromNodeId":"video.crop","toNodeId":"video.audio"}],"outputNodeIds":["video.crop","video.frame","video.audio"]});
    let mut bad = graph.clone();
    bad["nodes"][2]["config"]["seconds"] = json!(-1);
    assert_eq!(validate(&app, bad).await, 400);
    let wf = create(&app, graph).await;
    let done = run(&app, &wf).await;
    for (idx, kind) in ["video", "image", "audio"].into_iter().enumerate() {
        let row = resource(&db, &user, &done["outputs"][idx]).await;
        let file = LocalResourceStore::from_data_dir(db.data_dir())
            .resolve_path(&row.object_key)
            .unwrap();
        let meta = beeftv_media::probe::probe_local(file).await.unwrap();
        assert_eq!(row.kind, kind);
        assert_eq!(meta.has_audio, kind != "image");
        assert_eq!(meta.has_video, kind != "audio");
        if kind != "audio" {
            assert_eq!((meta.width, meta.height), (48, 64));
        }
        if kind != "image" {
            assert!(meta.duration_ms.abs_diff(1000) < 150);
        }
    }
}

#[tokio::test]
async fn stored_recipe_keeps_owned_original_after_source_cleanup_and_model_change() {
    let (app, db, user) = setup_app().await;
    png(&db, &user, "fixed").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let requests = calls.clone();
    let mock = Router::new().fallback(move |Json(request): Json<Value>| {
        requests.lock().unwrap().push(request);
        async {
            Json(json!({"choices":[{"message":{"role":"assistant","content":"回放完成"}}]}))
        }
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, mock).await.unwrap();
    });
    let config = |name: &str| {
        json!({"textModel":format!("a::{name}"),"channels":[{"id":"a","baseUrl":base,"apiKey":"credential-from-settings",
        "models":["reader","next","voice","motion","sample"],"modelProfiles":[
            {"model":"reader","capability":"text","protocol":"chat-completion"},
            {"model":"next","capability":"text","protocol":"chat-completion"},
            {"model":"motion","capability":"video","protocol":"openai-videos"},
            {"model":"voice","capability":"audio","protocol":"openai-audio"},
            {"model":"sample","capability":"image","protocol":"openai-image"}]}]})
    };
    let saved = model_config::save(db.data_dir(), config("reader"), 1).unwrap();
    let node = |kind: &str, id: &str| json!({"id":"source","role":"generation","mediaType":kind,"sourceTaskId":id});
    let graph = |kind: &str, id: &str| json!({"version":1,"nodes":[node(kind,id)],"edges":[],"outputNodeIds":["source"]});
    let other = router(&db, "foreign-workspace");
    let mut text_wf = Value::Null;
    for (kind, model, protocol) in [
        ("image", "sample", "openai-image"),
        ("video", "motion", "openai-videos"),
        ("audio", "voice", "openai-audio"),
        ("text", "reader", "chat-completion"),
    ] {
        assert_eq!(validate(&app, graph(kind, "missing")).await, 404);
        let source = format!("task-{kind}");
        let input = json!({"mode":kind,"prompt":"原任务提示词","config":{"model":model,"channelId":"a","interfaceType":protocol,
             "apiKeyEncrypted":"old-private-credential","audioVoice":"voice-id","audioSpeed":"1.4","videoSeconds":"7",
             "systemPrompt":"原系统提示词","vquality":"720p","seed":"82"},"referenceImages":[{"id":"sample-frame","storageKey":"resource:fixed"}],
             "metadata":{"clientOperationId":"old-op","nodeId":"old-node","videoStartFrameNodeId":"sample-frame"}});
        sqlx::query("INSERT INTO tasks(id,user_id,type,status,model,input_json,prompt,result_json,created_at,updated_at) VALUES (?,?,?,'succeeded',?,?,'原任务提示词','{}','','')")
           .bind(&source).bind(&user).bind(format!("canvas_{kind}")).bind(model).bind(input.to_string()).execute(db.pool()).await.unwrap();
        assert_eq!(validate(&other, graph(kind, &source)).await, 404);
        let wf = create(&app, graph(kind, &source)).await;
        let public = &wf["definition"]["nodes"][0];
        assert_eq!(public["config"]["modelOption"], format!("a::{model}"));
        for key in [
            "old-private-credential",
            "old-node",
            "old-op",
            "resource:fixed",
            "原系统提示词",
        ] {
            assert!(!wf.to_string().contains(key));
        }
        let row = repo::get_workflow(db.pool(), &user, wf["id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(row.recipe_cipher.starts_with("enc:v1:"));
        let clear = beeftv_core::crypto::decrypt(db.data_dir(), &row.recipe_cipher).unwrap();
        assert!(!clear.contains("old-private-credential") && !clear.contains("old-op"));
        let recipes: Value = serde_json::from_str(&clear).unwrap();
        let body = &recipes["source"]["Request"]["input"];
        assert_eq!(body["referenceImages"][0]["resourceId"], "fixed");
        match kind {
            "video" => {
                assert_eq!(body["config"]["videoSeconds"], "7");
                assert_eq!(body["metadata"]["videoStartFrameNodeId"], "sample-frame");
            }
            "audio" => {
                assert_eq!(body["config"]["audioVoice"], "voice-id");
                assert_eq!(body["config"]["audioSpeed"], "1.4");
            }
            "text" => text_wf = wf,
            _ => {}
        }
        sqlx::query("DELETE FROM tasks WHERE id=?")
            .bind(&source)
            .execute(db.pool())
            .await
            .unwrap();
    }
    let refs = repo::find_resource_references(db.pool(), &user, "fixed")
        .await
        .unwrap();
    assert!(
        refs.iter()
            .any(|r| r.entity_type == "canvas_workflow" && r.entity_id == text_wf["id"])
    );
    model_config::save(db.data_dir(), config("next"), saved).unwrap();
    let id = text_wf["id"].as_str().unwrap();
    let path = format!("/api/canvas-workflows/{id}");
    let mut editor = call(&app, Method::GET, &format!("{path}/editor"), None).await;
    assert_eq!(
        editor["workflow"]["definition"]["nodes"][0]["config"]["modelOption"],
        "a::reader"
    );
    editor["workflow"]["definition"]["nodes"][0]["config"]["prompt"] = json!("新版提示词");
    let next=call(&app,Method::PUT,&path,Some(json!({"expectedRevision":1,"name":"新版","definition":editor["workflow"]["definition"]}))).await;
    assert_eq!(next["revision"], 2);
    let done = run(&app, &text_wf).await;
    assert_eq!(done["outputs"][0]["text"], "回放完成");
    let received = calls.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0]["model"], "reader");
    assert!(
        received[0].to_string().contains("原任务提示词")
            && received[0].to_string().contains("data:image/png;base64,")
    );
    server.abort();
}
