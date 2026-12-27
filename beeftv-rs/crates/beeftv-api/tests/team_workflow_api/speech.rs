use super::*;
use beeftv_core::crypto;
use beeftv_domain::pricing::Kind;

#[tokio::test]
async fn bundled_audio_protocol_returns_binary_speech_from_custom_channel() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use beeftv_providers::{
        client::SafeHttpClient,
        media_protocol::{MediaGenerateRequest, execute_media_generation},
    };
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", socket.local_addr().unwrap());
    let server = Router::new().route(
        "/v1/audio/speech",
        axum::routing::post(|Json(body): Json<Value>| async move {
            assert_eq!(body["model"], "speech-model");
            assert_eq!(body["input"], "试音");
            ([("content-type", "audio/mpeg")], samples::mp3())
        }),
    );
    let listener = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
    let registry = PluginRegistry::with_builtins();
    assert!(registry.load_from_dir("../../../plugin-packages") > 0);
    assert!(
        registry
            .get("openai-audio")
            .unwrap()
            .expects_binary_payload()
    );
    let request = MediaGenerateRequest {
        resume_provider_request_id: None,
        kind: "audio".into(),
        base_url,
        api_key: "local".into(),
        secret_key: String::new(),
        model: "speech-model".into(),
        prompt: "试音".into(),
        input: json!({"mode":"audio","config":{"audioVoice":"speaker","audioFormat":"mp3"}}),
        plugin_id: Some("openai-audio".into()),
        extra_headers: vec![],
    };
    let (_tx, mut rx) = tokio::sync::watch::channel(false);
    let output = execute_media_generation(
        &SafeHttpClient::from_env().unwrap(),
        &registry,
        &request,
        |_| async { Ok(()) },
        |_, _| async {},
        &mut rx,
    )
    .await
    .unwrap();
    assert_eq!(output.outputs.len(), 1);
    assert_eq!(output.outputs[0].mime_type, "audio/mpeg");
    assert_eq!(
        STANDARD.decode(&output.outputs[0].b64_json).unwrap(),
        samples::mp3()
    );
    listener.abort();
}

async fn setup(f: &Fixture, base: &str) -> (Value, Value) {
    let dir = connection::system_dir(f.db.data_dir());
    std::fs::create_dir_all(&dir).unwrap();
    let mut snapshot = connection::Snapshot {
        authorization_origin: base.into(),
        provider_base_url: base.into(),
        market: "enterprise".into(),
        group: "enterprise".into(),
        token_id: "24".into(),
        account: json!({"id":"42"}),
        acked: true,
        encrypted_api_key: crypto::encrypt(&dir, "locally-owned-test-key").unwrap(),
        ..connection::Snapshot::empty("connected")
    };
    let (fp, target) = snapshot.credential(&dir).unwrap().fingerprints();
    snapshot.catalog = Some(
        json!({"connectionFingerprint":fp,"targetFingerprint":target,
        "models":[{"id":"audio-caption","supportedEndpointTypes":["audio.transcriptions"]}]}),
    );
    snapshot.store(&dir, 0).unwrap();
    repo::put_system_setting(
        f.db.pool(),
        "team_transcription_model_catalog",
        &json!({
            "revision":1,"connectionFingerprint":fp,"targetFingerprint":target,
            "models":[{"id":"audio-caption","displayName":"本地测试云转写"}]
        })
        .to_string(),
        &f.member,
    )
    .await
    .unwrap();
    Kind::Transcription
        .save(
            &f.db,
            &f.member,
            &json!({"revision":0,"items":[{"modelId":"audio-caption","pointsPerMinute":75}]}),
        )
        .await
        .unwrap();
    let ffmpeg = beeftv_media::ffmpeg::resolve_ffmpeg().unwrap();
    let path = f.db.data_dir().join("sample.wav");
    let made = tokio::process::Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=441:sample_rate=16000:duration=1",
            "-ac",
            "1",
            "-f",
            "wav",
        ])
        .arg(&path)
        .output()
        .await
        .unwrap();
    assert!(made.status.success());
    let wav = std::fs::read(&path).unwrap();
    let store = LocalResourceStore::from_data_dir(f.db.data_dir());
    let rid = Uuid::new_v4().to_string();
    let stored = store
        .put_bytes(&f.team, &rid, Some("sample.wav"), Some("audio/wav"), &wav)
        .await
        .unwrap();
    repo::create_resource(
        f.db.pool(),
        &f.team,
        repo::CreateResourceInput {
            id: Some(rid.clone()),
            kind: "audio".into(),
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: "audio/wav".into(),
            size: stored.size,
            width: 0,
            height: 0,
            duration_ms: 999_000,
            etag: stored.etag,
        },
    )
    .await
    .unwrap();
    let key = format!("resource:{rid}");
    let asset = repo::create_asset(
        f.db.pool(),
        &f.team,
        "audio".into(),
        "other".into(),
        "音频".into(),
        json!({"data":{"storageKey":key}}).to_string(),
        String::new(),
    )
    .await
    .unwrap();
    f.create_canvas("captions",json!({"nodes":[{"id":"audio-node","type":"audio","metadata":{"storageKey":key,"assetId":asset.id}}],"connections":[]})).await;
    let local = json!({"operationId":"voice-operation-1","canvasId":"captions","canvasRevision":1,"nodeId":"audio-node","resourceId":rid,"language":"zh"});
    let mut cloud = local.clone();
    cloud["operationId"] = json!("voice-operation-2");
    cloud["model"] = json!("audio-caption");
    (local, cloud)
}

async fn exercise(base: &str) {
    assert!(base.starts_with("http://127.0.0.1:"));
    assert_eq!(std::env::var("CANVAS_WHISPER_BASE_URL").unwrap(), base);
    assert_eq!(connection::origin().unwrap(), base);
    let mut f = Fixture::new().await;
    let (local, cloud) = setup(&f, base).await;
    let path = "/canvases/captions/transcriptions";
    let local_task = f.post(path, local.clone()).await;
    let local_view = f.poll(&format!("{path}/voice-operation-1")).await;
    assert_eq!(local_view["status"], "succeeded", "{local_view}");
    assert_eq!(local_view["taskId"], local_task["taskId"]);
    assert_eq!(
        local_view["result"]["segments"][0],
        json!({"startMs":125,"endMs":875,"text":"第一句"})
    );
    assert_eq!(
        local_view["result"]["srt"],
        "1\n00:00:00,125 --> 00:00:00,875\n第一句\n\n"
    );
    assert_eq!(
        f.post(path, local.clone()).await["taskId"],
        local_task["taskId"]
    );
    let mut edited = local.clone();
    edited["language"] = json!("en");
    assert_eq!(
        f.call(Method::POST, path, edited).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.balance().await, 100);
    let models = f.get("/transcription-models").await;
    assert_eq!(models[0]["id"], "audio-caption");
    let quotes = "/canvases/captions/transcription-quotes";
    let q = f.post(quotes, cloud.clone()).await;
    assert_eq!(q["durationMs"], 1000, "忽略未验证的素材时长");
    assert_eq!(q["points"], 2);
    assert_eq!(f.post(quotes, cloud.clone()).await, q);
    let cloud_path = "/canvases/captions/cloud-transcriptions";
    let accept =
        json!({"canvasId":"captions","operationId":cloud["operationId"],"quoteId":q["quoteId"]});
    let mut mismatch = accept.clone();
    mismatch["quoteId"] = json!("wrong");
    assert_eq!(
        f.call(Method::POST, cloud_path, mismatch).await.0,
        StatusCode::CONFLICT
    );
    let first = f.post(cloud_path, accept.clone()).await;
    let status_path = format!("{cloud_path}/voice-operation-2");
    let view = f.poll(&status_path).await;
    assert_eq!(view["status"], "succeeded", "{view}");
    assert_eq!(view["result"]["segments"][0]["text"], "云端字幕");
    assert_eq!(first["taskId"], view["taskId"]);
    f.restart().await;
    assert_eq!(f.post(cloud_path, accept).await["taskId"], view["taskId"]);
    assert_eq!(f.balance().await, 98);
    let other = create_team(&f.app, &f.owner, "另一组").await;
    assert_eq!(
        request(
            &f.app,
            Method::GET,
            &format!("/api/team{status_path}"),
            &other,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    f.api(
        Method::PUT,
        "/canvases/captions",
        json!({"revision":1,"document":{"title":"修改后"}}),
    )
    .await;
    let stale = f.get(&status_path).await;
    assert_eq!(stale["stale"], true);
    assert!(stale["result"].is_null());
    let mut unanswered = cloud;
    unanswered["canvasRevision"] = json!(2);
    unanswered["operationId"] = json!("voice-operation-3");
    let quoted = f.post(quotes, unanswered.clone()).await;
    let original = json!({"canvasId":"captions","operationId":unanswered["operationId"],"quoteId":quoted["quoteId"]});
    let received = f.post(cloud_path, original.clone()).await;
    let uncertain = f.poll(&format!("{cloud_path}/voice-operation-3")).await;
    assert_eq!(uncertain["uncertain"], true, "{uncertain}");
    assert_eq!(
        f.post(cloud_path, original).await["taskId"],
        received["taskId"]
    );
    unanswered["operationId"] = json!("voice-operation-4");
    let (status, error) = f.call(Method::POST, quotes, unanswered).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["reason"], "team_transcription_uncertain");
    assert_eq!(f.balance().await, 96);
    f.close().await;
}

#[tokio::test]
#[ignore = "需要带音频解码器的 FFmpeg，在本机受控 HTTP 服务下运行"]
async fn scoped_transcripts_use_real_audio_and_charge_the_measured_time_once() {
    const FLAG: &str = "BEEFTV_SPEECH_FIXTURE";
    if let Ok(base) = std::env::var(FLAG) {
        exercise(&base).await;
        return;
    }
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", socket.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(vec![]));
    let counter = calls.clone();
    let upstream = Router::new().fallback(
        move |uri: axum::http::Uri, h: axum::http::HeaderMap, data: axum::body::Bytes| {
            let path = uri.to_string();
            let missing = {
                let mut calls = counter.lock().unwrap();
                calls.push(path.clone());
                calls.len() == 3
            };
            let local = path == "/inference";
            let content = String::from_utf8_lossy(&data);
            assert!(
                content.contains("verbose_json")
                    && content.contains("RIFF")
                    && content.contains("name=\"language\"\r\n\r\nzh")
            );
            if local {
                assert!(!h.contains_key("authorization"));
                assert!(!content.contains("name=\"model\""));
            } else {
                assert!(content.contains("name=\"model\"\r\n\r\naudio-caption"));
                assert_eq!(h["authorization"], "Bearer locally-owned-test-key");
            }
            let text = if local { " 第一句 " } else { "云端字幕" };
            async move {
                if missing {
                    return Json(json!({"segments":[]}));
                }
                Json(json!({"language":"zh","segments":[{"start":0.125,"end":0.875,"text":text}]}))
            }
        },
    );
    let handle = tokio::spawn(async move { axum::serve(socket, upstream).await.unwrap() });
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "speech::scoped_transcripts_use_real_audio_and_charge_the_measured_time_once",
            "--nocapture",
        ])
        .env(FLAG, &origin)
        .env("BEEFTV_ENTERPRISE_TEST_ORIGIN", &origin)
        .env("CANVAS_WHISPER_BASE_URL", &origin)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    handle.abort();
    assert!(status.success());
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "/inference",
            "/v1/audio/transcriptions",
            "/v1/audio/transcriptions"
        ]
    );
}
