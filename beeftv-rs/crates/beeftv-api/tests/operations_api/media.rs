use super::*;

async fn review_cases(w: &Workspace, c: &Headers, question: &Value) {
    use axum::{http::StatusCode, response::IntoResponse};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let calls = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock = format!("http://{}/v1", listener.local_addr().unwrap());
    let app=Router::new().route("/v1/chat/completions",post(move|Json(body):Json<Value>|async move{
        calls.fetch_add(1,Ordering::SeqCst);
        assert_eq!(body["messages"][1]["content"][0]["type"],"input_audio");
        assert_eq!(body["stream"],false);
        assert_eq!(body["thinking_enabled"],false);
        let bytes=STANDARD.decode(text(&body["messages"][1]["content"][0]["input_audio"],"data")).unwrap();
        assert_eq!(&bytes[..4],b"RIFF");
        let mut doc=json!({"id":"response","request_id":"review-test","usage":{"total_tokens":42},
            "choices":[{"message":{"content":"无对白。"},"finish_reason":"stop"}]});
        match text(&body["messages"][1]["content"][1],"text"){
            "截断"=>doc["choices"][0]["finish_reason"]=json!("length"),
            "多条"=>doc["choices"]=json!([doc["choices"][0],doc["choices"][0]]),
            "超长"=>doc["choices"][0]["message"]["content"]=json!("很".repeat(22000)),
            "空白"=>doc["choices"][0]["message"]["content"]=json!("   "),
            "未停止"=>{doc["choices"][0].as_object_mut().unwrap().remove("finish_reason");}
            "错误"=>return (StatusCode::BAD_GATEWAY,"sensitive-provider-message").into_response(),
            "断流"=>{
                let chunks=futures::stream::iter([
                    Ok(axum::body::Bytes::from_static(b"{\"choices\":[")),
                    Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof,"interrupted")),
                ]);
                return axum::response::Response::new(Body::from_stream(chunks))
            }
            _=>{}
        }
        Json(doc).into_response()
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    beeftv_core::model_config::save(
        w.db.data_dir(),
        json!({"mediaReviewModel":"local::review","channels":[{
        "id":"local","baseUrl":mock,"models":["review"],"enabled":true,
        "modelProfiles":[{"model":"review","capability":"text","protocol":"chat-completion"}]}]}),
        1,
    )
    .unwrap();
    let reviewed = w.run(c, "media.review", "", question.clone(), 200).await;
    assert_eq!(reviewed["result"]["review"]["observations"], "无对白。");
    assert_eq!(reviewed["result"]["review"]["requestId"], "review-test");
    assert_eq!(reviewed["result"]["review"]["usage"]["total_tokens"], 42);
    for (index, case) in [
        "正常",
        "截断",
        "多条",
        "超长",
        "空白",
        "未停止",
        "错误",
        "断流",
    ]
    .iter()
    .enumerate()
    {
        let mut args = question.clone();
        args["question"] = json!(case);
        let op = format!("review-{index}");
        for repeat in [false, true] {
            let result = w
                .run(
                    c,
                    "media.review",
                    &op,
                    args.clone(),
                    if index == 0 { 200 } else { 412 },
                )
                .await;
            if index == 0 {
                assert_eq!(result["replayed"], repeat);
                assert_eq!(result["result"]["review"]["observations"], "无对白。");
            } else {
                let reason = if index < 6 {
                    "media_review_incomplete"
                } else {
                    "media_review_failed"
                };
                assert_eq!(result["reason"], reason, "{case} {result}");
                assert!(!result.to_string().contains("sensitive-provider-message"));
            }
        }
        assert_eq!(hits.load(Ordering::SeqCst), index + 2);
    }
    w.run(c, "media.review", "review-0", question.clone(), 409)
        .await;
    assert_eq!(hits.load(Ordering::SeqCst), 9);
    server.abort();
}

#[tokio::test]
async fn binding_owned_assets_versioned_images_timeline_and_zip() {
    let w = Workspace::new().await;
    let c = w.client("read-write", "caller").await;
    w.store("image", &png(), "image/png").await;
    w.store("elsewhere", &png(), "image/png").await;
    repo::upsert_asset(
        w.db.pool(),
        &w.user,
        "hero",
        "image".into(),
        "other".into(),
        "active".into(),
        "主角".into(),
        String::new(),
        String::new(),
        json!({"data":{"storageKey":"resource:image"}}).to_string(),
    )
    .await
    .unwrap();
    w.canvas("c", json!([{"id":"cover","type":"image","title":"封面"}]))
        .await;
    let p = json!({"canvasId":"c","nodeId":"cover","assetId":"hero","expectedRevision":1});
    let mut forged = p.clone();
    forged["resourceId"] = json!("elsewhere");
    w.run(&c, "canvas.node.bind_asset", "forged", forged, 400)
        .await;
    let attached = w.run(&c, "canvas.node.bind_asset", "bind", p, 200).await;
    assert_eq!(attached["result"]["resourceId"], "image");
    let overview = w
        .run(
            &c,
            "media.overview",
            "",
            json!({"canvasId":"c","nodeId":"cover"}),
            200,
        )
        .await;
    let version = &overview["result"]["source"]["version"];
    assert_eq!(version.as_str().unwrap().len(), 64);
    assert_eq!(overview["result"]["image"]["originalWidth"], 12);
    w.run(
        &c,
        "media.overview",
        "",
        json!({"canvasId":"c","nodeId":"cover","resourceId":"elsewhere"}),
        403,
    )
    .await;
    w.run(
        &c,
        "media.inspect",
        "",
        json!({"canvasId":"c","nodeId":"cover","expectedVersion":"stale"}),
        409,
    )
    .await;
    let crop = w
        .run(
            &c,
            "media.inspect",
            "",
            json!({"canvasId":"c","assetId":"hero","expectedVersion":version,
        "imageCrop":{"x":0.25,"y":0.25,"width":0.5,"height":0.5}}),
            200,
        )
        .await;
    let cropped = STANDARD
        .decode(text(&crop["result"]["content"][0], "data"))
        .unwrap();
    let image = image::load_from_memory(&cropped).unwrap();
    assert_eq!((image.width(), image.height()), (6, 4));
    let clip = json!({"id":"clip","trackId":"v","kind":"image","nodeId":"cover","durationMs":500,"startMs":0});
    let timeline = json!({"version":2,"durationMs":500,"tracks":[{"id":"v","kind":"video"}],"clips":[clip],
        "output":{"width":320,"height":240,"fps":24}});
    let mut invalid = timeline.clone();
    invalid["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"clip2","trackId":"v",
        "kind":"image","nodeId":"cover","durationMs":500,"startMs":10}));
    w.run(
        &c,
        "canvas.timeline.update",
        "overlap",
        json!({"canvasId":"c","expectedRevision":2,"timeline":invalid}),
        400,
    )
    .await;
    w.run(
        &c,
        "canvas.timeline.update",
        "timeline",
        json!({"canvasId":"c","expectedRevision":2,"timeline":timeline}),
        200,
    )
    .await;
    let refresh = w
        .run(
            &c,
            "canvas.timeline.update",
            "refresh",
            json!({"canvasId":"c","expectedRevision":3,"refreshNodeIds":["cover"]}),
            200,
        )
        .await;
    assert_eq!(
        refresh["result"]["timeline"]["clips"][0]["directMedia"]["storageKey"],
        "resource:image"
    );
    let export = w
        .run(
            &c,
            "canvas.project.export",
            "export",
            json!({"canvasId":"c","expectedRevision":4}),
            200,
        )
        .await;
    let r = repo::get_resource(w.db.pool(), &w.user, text(&export["result"], "resourceId"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.mime_type, "application/zip");
    let bytes = LocalResourceStore::from_data_dir(w.db.data_dir())
        .read_bytes(&r.object_key)
        .await
        .unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let manifest: Value =
        serde_json::from_reader(archive.by_name("projects.json").unwrap()).unwrap();
    assert_eq!(manifest["app"], "infinite-canvas");
    assert_eq!(manifest["version"], 4);
    assert_eq!(
        manifest["projects"][0]["files"].as_array().unwrap().len(),
        1
    );
    let path = text(&manifest["projects"][0]["files"][0], "path");
    let mut file_data = Vec::new();
    std::io::Read::read_to_end(&mut archive.by_name(path).unwrap(), &mut file_data).unwrap();
    assert_eq!(file_data, png());
    assert_eq!(
        w.run(&c, "project.media.search", "", json!({"canvasId":"c"}), 200)
            .await["result"]["total"],
        2
    );
    assert_eq!(
        w.run(
            &c,
            "project.canvas.search",
            "",
            json!({"canvasId":"c"}),
            200
        )
        .await["result"]["items"][0]["canvasId"],
        "c"
    );
    assert_eq!(
        w.run(&c, "asset.get", "", json!({"assetId":"hero"}), 200)
            .await["result"]["assetId"],
        "hero"
    );
    assert_eq!(
        w.run(&c, "asset.list", "", json!({"kind":"image"}), 200)
            .await["result"]["total"],
        1
    );
}

#[tokio::test]
#[ignore = "需要 FFmpeg、FFprobe 和 libx264"]
async fn local_clip_checks_render_and_review_use_only_bound_media() {
    use tokio::process::Command;
    let w = Workspace::new().await;
    let c = w.client("read-write", "caller").await;
    let ffmpeg = beeftv_media::ffmpeg::resolve_ffmpeg().unwrap();
    let path = w.db.data_dir().join("sample.mp4");
    let generated = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=160x120:r=24:d=1,drawbox=color=black:t=fill:enable='between(t,0.35,0.65)'",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=600:sample_rate=48000:duration=1,volume=0:enable='between(t,0.35,0.65)'",
            "-t",
            "1",
            "-threads",
            "1",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .status()
        .await
        .unwrap();
    assert!(generated.success());
    let bytes = std::fs::read(path).unwrap();
    w.store("clip", &bytes, "video/mp4").await;
    w.store("poster", &png(), "image/png").await;
    for (id, kind, rid) in [("film", "video", "clip"), ("cover", "image", "poster")] {
        repo::upsert_asset(
            w.db.pool(),
            &w.user,
            id,
            kind.into(),
            "other".into(),
            "active".into(),
            id.into(),
            String::new(),
            String::new(),
            json!({"data":{"storageKey":format!("resource:{rid}")}}).to_string(),
        )
        .await
        .unwrap();
    }
    w.canvas(
        "c",
        json!([{"id":"n","type":"video","metadata":{"storageKey":"resource:clip","assetId":"film"}},
            {"id":"pic","type":"image","metadata":{"storageKey":"resource:poster","assetId":"cover"}},
            {"id":"out","type":"video"}]),
    )
    .await;
    let overview = w
        .run(
            &c,
            "media.overview",
            "",
            json!({"canvasId":"c","nodeId":"n"}),
            200,
        )
        .await;
    let result = &overview["result"];
    assert_eq!(result["content"].as_array().unwrap().len(), 3);
    let args = json!({"canvasId":"c","nodeId":"n","expectedVersion":result["source"]["version"],"startMs":150,"endMs":950});
    let checked = w.run(&c, "media.check", "", args.clone(), 200).await;
    assert!(
        !checked["result"]["blackIntervals"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{checked}"
    );
    assert!(
        !checked["result"]["silenceIntervals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut bundle = args.clone();
    bundle.as_object_mut().unwrap().remove("startMs");
    bundle.as_object_mut().unwrap().remove("endMs");
    bundle["evidence"] =
        json!({"startMs":150,"endMs":950,"modes":["frames","audio","video"],"checks":true});
    let batch = w.run(&c, "media.overview", "", bundle.clone(), 200).await;
    let combined = &batch["result"];
    assert_eq!(combined["source"], checked["result"]["source"]);
    assert_eq!(combined["content"].as_array().unwrap().len(), 6);
    assert_eq!(
        combined["evidence"],
        json!(["frames", "audio", "video", "check"])
    );
    assert_eq!(
        combined["content"][0]["source"]["timestampKind"],
        "requested_seek"
    );
    assert_eq!(combined["content"][4]["mimeType"], "audio/wav");
    assert_eq!(combined["content"][5]["mimeType"], "video/mp4");
    let mut evidence = combined.clone();
    beeftv_agent::attachments::Prepared::default()
        .absorb_tool("media_overview", &mut evidence)
        .unwrap();
    assert_eq!(
        evidence["content"][0]["source"]["timestampKind"],
        "requested_seek"
    );
    assert!(evidence["content"][4].get("data").is_none());
    assert!(evidence["content"][5].get("data").is_none());
    for key in [
        "blackIntervals",
        "silenceIntervals",
        "meanDb",
        "peakDb",
        "silenceDetection",
        "note",
    ] {
        assert_eq!(combined[key], checked["result"][key], "{key}");
    }
    assert_eq!(
        combined["silenceDetection"],
        json!({"noiseDb":-35,"minimumDurationMs":120,"timestampKind":"source_time"})
    );
    assert!(combined["meanDb"].is_number() && combined["peakDb"].is_number());
    for key in ["blackIntervals", "silenceIntervals"] {
        let interval = &combined[key][0];
        assert!(
            (290..=440).contains(&interval["startMs"].as_i64().unwrap()),
            "{key} {interval}"
        );
        assert!(
            (580..=740).contains(&interval["endMs"].as_i64().unwrap()),
            "{key} {interval}"
        );
    }
    bundle["evidence"]["modes"] = json!(["audio", "audio"]);
    w.run(&c, "media.overview", "", bundle, 400).await;
    let mut question = args.clone();
    question["mode"] = json!("audio");
    question["question"] = json!("有声音吗？");
    w.run(&c, "media.review", "", question.clone(), 412).await;
    review_cases(&w, &c, &question).await;
    let mut time = json!({"version":2,"durationMs":700,"tracks":[{"id":"v","kind":"video"},{"id":"a","kind":"audio"}],
        "clips":[{"id":"clip","trackId":"v","kind":"image","directMedia":{"storageKey":"resource:poster"},"durationMs":700,"startMs":0},
        {"id":"voice","trackId":"a","kind":"audio","nodeId":"n","durationMs":700,"startMs":0}],
        "output":{"width":320,"height":240,"fps":24,"burnSubtitles":false}});
    w.run(
        &c,
        "canvas.timeline.update",
        "update",
        json!({"canvasId":"c","expectedRevision":1,"timeline":time}),
        200,
    )
    .await;
    time.as_object_mut().unwrap().remove("output");
    time["clips"][1]["volume"] = json!(0.8);
    w.run(
        &c,
        "canvas.timeline.update",
        "keep-output",
        json!({"canvasId":"c","expectedRevision":2,"timeline":time}),
        200,
    )
    .await;
    let reopened = w.read("c").await;
    assert_eq!(reopened["timeline"]["output"]["burnSubtitles"], false);
    assert_eq!(
        reopened["timeline"]["clips"][1]["directMedia"]["kind"],
        "video"
    );
    let render = w
        .run(
            &c,
            "canvas.timeline.render",
            "render",
            json!({"canvasId":"c","expectedRevision":3}),
            200,
        )
        .await;
    let waited = w
        .run(
            &c,
            "task.wait",
            "",
            json!({"taskId":render["result"]["taskId"],"timeoutMs":18000}),
            200,
        )
        .await;
    assert_eq!(waited["result"]["completed"], true, "{waited}");
    let output = &waited["result"]["tasks"][0]["outputs"][0];
    assert_eq!(output["kind"], "video");
    let task = text(&render["result"], "taskId");
    let media = repo::get_resource(w.db.pool(), &w.user, text(output, "resourceId"))
        .await
        .unwrap()
        .unwrap();
    let file = LocalResourceStore::from_data_dir(w.db.data_dir())
        .read_bytes(&media.object_key)
        .await
        .unwrap();
    let proof = w.db.data_dir().join("proof.mp4");
    std::fs::write(&proof, file).unwrap();
    let probe = Command::new(beeftv_media::ffmpeg::resolve_ffprobe().unwrap())
        .args(["-v", "error", "-of", "json", "-show_streams"])
        .arg(&proof)
        .output()
        .await
        .unwrap();
    assert!(probe.status.success());
    let streams = serde_json::from_slice::<Value>(&probe.stdout).unwrap()["streams"]
        .as_array()
        .unwrap()
        .clone();
    let video = streams.iter().find(|v| v["codec_type"] == "video").unwrap();
    assert_eq!(video["width"], 320);
    assert_eq!(video["height"], 240);
    assert_eq!(video["r_frame_rate"], "24/1");
    assert!(streams.iter().any(|v| v["codec_type"] == "audio"));
    let bound = w
        .run(
            &c,
            "canvas.task.bind",
            &format!("attach-node:{task}:out:0"),
            json!({"canvasId":"c","nodeId":"out","taskId":task}),
            200,
        )
        .await;
    assert_eq!(bound["result"]["bindingStatus"], "bound");
    assert_eq!(bound["result"]["resourceId"], output["resourceId"]);
}
