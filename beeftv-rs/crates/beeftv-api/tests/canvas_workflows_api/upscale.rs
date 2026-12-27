//! 官方超分和导入配方都走个人任务队列。回环只接受统一协议和单次提交。
use super::recipes::{create, png, resource, run, validate};
use super::*;
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Uri},
    response::IntoResponse,
};
use beeftv_core::{connection, crypto};
use beeftv_media::ffmpeg;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const CHILD: &str = "BEEFTV_WORKFLOW_UPSCALE_TEST";
#[derive(Default)]
struct Server {
    base: String,
    ticket: Value,
    video: Vec<u8>,
    image: Vec<u8>,
    posts: Vec<String>,
}

async fn reply(
    State(server): State<Arc<Mutex<Server>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut s = server.lock().unwrap();
    let path = uri.path();
    if path.starts_with("/v1/") {
        assert_eq!(headers["authorization"], "Bearer fixture-workflow");
        assert_eq!(headers["x-beefapi-media-protocol"], "managed-media-v1");
    } else {
        assert!(!headers.contains_key("authorization"));
    }
    let v = if method == Method::POST {
        serde_json::from_slice(&body).unwrap()
    } else {
        Value::Null
    };
    match path {
        "/v1/models"=>([("x-beefapi-media-protocol","managed-media-v1")],Json(json!({"media_protocol":{
             "version":"managed-media-v1","task_submit_url":"/v1/media/tasks","task_query_url_template":"/v1/media/tasks/{task_ref}",
             "uploads_url":"/v1/media/uploads","supported_media_types":["upscale","audio","video","image"]},
             "data":[{"id":"old-audio","media_capabilities_version":"one","media_capabilities":{"audio":{
                "operations":["synthesize"],"max_outputs":1,"options":["voice","speed","instructions"],"reference_kinds":["image"]}}}]}))).into_response(),
        "/v1/media/uploads"=>{s.ticket=v;Json(json!({"ticket":"fixture","upload_url":format!("{}/put",s.base)})).into_response()}
        "/put"=>{assert_eq!(method,Method::PUT);assert_eq!(s.ticket["sha256"],hex::encode(Sha256::digest(&body)));StatusCode::OK.into_response()}
        "/v1/media/uploads/complete"=>{
            let mut completed=s.ticket.clone();completed["url"]=json!(format!("{}/signed",s.base));Json(completed).into_response()
        }
        "/v1/media/tasks" if v["media_type"]!="upscale"=>{
             let id=headers["idempotency-key"].to_str().unwrap();
             assert_eq!(v["task_ref"],id);
             let kind=v["media_type"].as_str().unwrap();
             let model=format!("old-{kind}");
             assert_eq!(v["model"],model);
             assert_eq!(v["input"]["prompt"],format!("固定系统\n\n来源{kind}"));
             assert_eq!(v["input"]["references"][0]["kind"],"image");
             assert_eq!(v["input"]["references"][0]["url"],format!("{}/signed",s.base));
             assert_eq!(v["input"]["references"][0]["role"],if kind=="video"{"first_frame"}else{"reference"});
             match kind{
                "image"=>{assert_eq!(v["operation"],"edit");assert_eq!(v["options"]["size"],"1024x1024");assert_eq!(v["options"]["quality"],"high");}
                "video"=>{assert_eq!(v["operation"],"image_to_video");assert_eq!(v["options"]["seconds"].as_f64(),Some(7.));assert_eq!(v["options"]["resolution"],"720p");assert_eq!(v["options"]["generate_audio"],true);}
                "audio"=>{assert_eq!(v["operation"],"synthesize");assert_eq!(v["options"],json!({"voice":"fixed-voice","speed":1.2,"instructions":"缓慢"}));}
                _=>panic!("错误类型 {kind}")
             }
             assert!(!s.posts.contains(&model));s.posts.push(model);
             Json(json!({"task_ref":id,"media_type":kind,"status":"completed","billing_state":"settled",
                "outputs":[{"kind":kind,"url":format!("{}/{kind}",s.base)}]})).into_response()
        }
        "/v1/media/tasks"=>{
             assert_eq!(v["media_type"],"upscale");
             let id=headers["idempotency-key"].to_str().unwrap();
             assert_eq!(v["task_ref"],id);
             let k=s.ticket["kind"].as_str().unwrap().to_owned();
             assert_eq!(v["input"]["references"][0]["role"],"source");
             assert_eq!(v["input"]["references"][0]["kind"],k);
             assert_eq!(v["options"]["upscale_factor"],2);
             assert!(!s.posts.contains(&k));s.posts.push(k.clone());
             Json(json!({"task_ref":id,"media_type":"upscale","status":"completed","billing_state":"settled",
                "outputs":[{"kind":k,"url":format!("{}/{k}",s.base)}]})).into_response()
        }
        "/image"=>([("content-type","image/png")],s.image.clone()).into_response(),
        "/video"=>([("content-type","video/mp4")],s.video.clone()).into_response(),
        "/audio"=>{
            let mut wav=b"RIFF".to_vec();
            wav.extend_from_slice(&1636u32.to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            for n in [16_u32,65537,8000,16000,1048578]{wav.extend_from_slice(&n.to_le_bytes());}
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&1600u32.to_le_bytes());
            wav.resize(1644,0);
            ([("content-type","audio/wav")],wav).into_response()
        }
        _=>panic!("错误接口 {path}")
    }
}

async fn exercise(video: bool) {
    let (app, db, owner) = setup_app().await;
    let base = std::env::var("BEEFTV_ENTERPRISE_TEST_ORIGIN").unwrap();
    assert!(base.starts_with("http://127.0.0.1:"));
    let mut snapshot = connection::Snapshot {
        authorization_origin: base.clone(),
        provider_base_url: base,
        acked: true,
        account: json!({"id":33}),
        token_id: "12".into(),
        market: "enterprise".into(),
        group: "enterprise".into(),
        encrypted_api_key: crypto::encrypt(db.data_dir(), "fixture-workflow").unwrap(),
        ..connection::Snapshot::empty("connected")
    };
    let (conn, target) = snapshot.credential(db.data_dir()).unwrap().fingerprints();
    snapshot.catalog = Some(
        json!({"connectionFingerprint":conn,"targetFingerprint":target,
        "models":[{"id":"old-image","capability":"image","protocol":"openai-image"},
            {"id":"old-audio","capability":"audio","protocol":"openai-audio"},
            {"id":"old-video","capability":"video","protocol":"openai-videos"}]}),
    );
    snapshot.store(db.data_dir(), 0).unwrap();
    png(&db, &owner, "image-source").await;
    if video {
        sample_clip(&db, &owner, "video-source", true).await;
    }
    let mut nodes = vec![];
    let mut edges = vec![];
    let mut outputs = vec![];
    for kind in ["image", "video"] {
        if kind == "video" && !video {
            continue;
        }
        let row = beeftv_domain::pricing::upscale_modes()
            .iter()
            .find(|r| r["mediaType"] == kind)
            .unwrap();
        let preset = format!(
            "{}|{}",
            row["mode"].as_str().unwrap(),
            row["models"][0].as_str().unwrap()
        );
        let source = format!("{kind}-source");
        nodes.push(json!({"id":source,"resourceId":source,"role":"constant","mediaType":kind}));
        nodes.push(json!({"id":kind,"role":"operation","operationId":format!("{kind}.ai-upscale"),"mediaType":kind,
            "config":{"channelId":"beeftv","preset":preset,"scale":2,"outputFormat":row["outputFormats"][0]}}));
        edges.push(json!({"fromNodeId":source,"toNodeId":kind,"toPort":kind}));
        outputs.push(kind);
    }
    let graph = json!({"nodes":nodes,"edges":edges,"outputNodeIds":outputs});
    let mut bad = graph.clone();
    bad["nodes"][1]["config"]["scale"] = json!(10);
    assert_eq!(validate(&app, bad).await, 400);
    let wf = create(&app, graph).await;
    let done = run(&app, &wf).await;
    for (idx, kind) in outputs.iter().enumerate() {
        let out = resource(&db, &owner, &done["outputs"][idx]).await;
        assert_eq!(&out.kind, kind);
        assert_eq!(
            (out.width, out.height),
            if *kind == "image" {
                (240, 160)
            } else {
                (192, 128)
            }
        );
        let step = &done["steps"][idx];
        let task = repo::get_task(db.pool(), &owner, step["taskId"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(beeftv_tasks::worker::team_media::is_personal_upscale(&task));
        assert!(task.project_id.is_empty());
    }
    let mut source_nodes = vec![];
    let mut ids = vec![];
    for kind in ["image", "video", "audio"] {
        if !video && kind == "video" {
            continue;
        }
        let task = format!("old-source-{kind}");
        let model = format!("old-{kind}");
        let mut input = json!({"mode":kind,"prompt":format!("来源{kind}"),
            "config":{"credentialRef":"beeftv","model":model,"channelId":"beeftv","systemPrompt":"固定系统"},
            "referenceImages":[{"id":"initial","storageKey":"resource:image-source"}]});
        let cfg = &mut input["config"];
        match kind {
            "image" => {
                cfg["size"] = json!("1024x1024");
                cfg["quality"] = json!("high");
            }
            "video" => {
                cfg["vquality"] = json!("720p");
                cfg["videoSeconds"] = json!("7");
                cfg["videoGenerateAudio"] = json!("true");
                input["metadata"] = json!({"videoStartFrameNodeId":"initial"});
            }
            "audio" => {
                cfg["audioVoice"] = json!("fixed-voice");
                cfg["audioSpeed"] = json!("1.2");
                cfg["audioInstructions"] = json!("缓慢");
            }
            _ => unreachable!(),
        }
        sqlx::query("INSERT INTO tasks(id,user_id,type,status,model,input_json,result_json,created_at,updated_at) VALUES (?,?,?,'succeeded',?,?,'{}','','')")
            .bind(&task).bind(&owner).bind(format!("canvas_{kind}")).bind(model).bind(input.to_string()).execute(db.pool()).await.unwrap();
        source_nodes
            .push(json!({"id":kind,"role":"generation","mediaType":kind,"sourceTaskId":task}));
        ids.push(kind);
    }
    let task_wf = create(
        &app,
        json!({"nodes":source_nodes,"edges":[],"outputNodeIds":ids}),
    )
    .await;
    sqlx::query("DELETE FROM tasks WHERE user_id=? AND id LIKE 'old-source-%'")
        .bind(&owner)
        .execute(db.pool())
        .await
        .unwrap();
    let dir = db.data_dir();
    beeftv_core::model_config::save(
        dir,
        json!({"imageModel":"other","audioModel":"other","videoModel":"other","channels":[]}),
        1,
    )
    .unwrap();
    let url = format!(
        "/api/canvas-workflows/{}/runs",
        task_wf["id"].as_str().unwrap()
    );
    let (status, data) = send_json(
        &app,
        Method::POST,
        &url,
        Some(json!({"clientOperationId":"source-recipe-run"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let replayed = wait_for_run(&app, &data).await;
    assert_eq!(replayed["status"], "succeeded", "{replayed}");
    assert_eq!(replayed["outputs"].as_array().unwrap().len(), ids.len());
}

#[tokio::test]
async fn official_upscale_steps() {
    let video = ffmpeg::resolve_ffmpeg().is_ok() && ffmpeg::resolve_ffprobe().is_ok();
    if std::env::var_os(CHILD).is_some() {
        return exercise(video).await;
    }
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let dir = std::env::temp_dir().join(format!("workflow-upscale-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(240, 160)
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    let mut server = Server {
        base: base.clone(),
        image: buffer.into_inner(),
        ..Default::default()
    };
    if video {
        let file = dir.join("upscaled.mp4");
        let mut cmd = tokio::process::Command::new(ffmpeg::resolve_ffmpeg().unwrap());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        assert!(
            cmd.args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=192x128:r=30:d=1",
                "-threads",
                "1",
                "-c:v",
                "libx264"
            ])
            .arg(&file)
            .status()
            .await
            .unwrap()
            .success()
        );
        server.video = std::fs::read(file).unwrap();
    }
    let s = Arc::new(Mutex::new(server));
    let mock = Router::new().fallback(reply).with_state(s.clone());
    let handle = tokio::spawn(async move {
        axum::serve(socket, mock).await.unwrap();
    });
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "upscale::official_upscale_steps", "--nocapture"])
        .env(CHILD, "1")
        .env("BEEFTV_ENTERPRISE_TEST_ORIGIN", &base)
        .env("NO_PROXY", "localhost,127.0.0.1")
        .env("no_proxy", "localhost,127.0.0.1")
        .env("TEMP", &dir)
        .env("TMP", &dir)
        .env("TMPDIR", &dir)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    handle.abort();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(status.success());
    assert_eq!(s.lock().unwrap().posts.len(), if video { 5 } else { 3 });
}
