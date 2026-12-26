use super::*;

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
    w.run(&c, "canvas.node.bind_asset", "forged", forged, 400).await;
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
    let clip =
        json!({"id":"clip","trackId":"v","kind":"image","nodeId":"cover","durationMs":500,"startMs":0});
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
    let manifest: Value = serde_json::from_reader(archive.by_name("projects.json").unwrap()).unwrap();
    assert_eq!(manifest["app"], "infinite-canvas");
    assert_eq!(manifest["version"], 4);
    assert_eq!(manifest["projects"][0]["files"].as_array().unwrap().len(), 1);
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
        w.run(&c, "project.canvas.search", "", json!({"canvasId":"c"}), 200)
            .await["result"]["items"][0]["canvasId"],
        "c"
    );
    assert_eq!(
        w.run(&c, "asset.get", "", json!({"assetId":"hero"}), 200).await["result"]["assetId"],
        "hero"
    );
    assert_eq!(
        w.run(&c, "asset.list", "", json!({"kind":"image"}), 200).await["result"]["total"],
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
            "color=black:s=160x120:r=24:d=1",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=mono",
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
    w.canvas(
        "c",
        json!([{"id":"n","type":"video","metadata":{"storageKey":"resource:clip"}},{"id":"out","type":"video"}]),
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
    let args = json!({"canvasId":"c","nodeId":"n","expectedVersion":result["source"]["version"],"startMs":0,"endMs":850});
    let checked = w.run(&c, "media.check", "", args.clone(), 200).await;
    assert!(
        !checked["result"]["blackIntervals"].as_array().unwrap().is_empty(),
        "{checked}"
    );
    assert!(
        !checked["result"]["silenceIntervals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut question = args.clone();
    question["mode"] = json!("audio");
    question["question"] = json!("有声音吗？");
    w.run(&c, "media.review", "", question.clone(), 412).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["messages"][1]["content"][0]["type"], "input_audio");
            let bytes = STANDARD
                .decode(text(&body["messages"][1]["content"][0]["input_audio"], "data"))
                .unwrap();
            assert_eq!(&bytes[..4], b"RIFF");
            Json(json!({"id":"review-test","choices":[{"message":{"content":"无对白。"}}]}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    beeftv_core::model_config::save(
        w.db.data_dir(),
        json!({"mediaReviewModel":"local::review","channels":[{"id":"local",
        "baseUrl":mock,"models":["review"],"enabled":true}]}),
        1,
    )
    .unwrap();
    let reviewed = w.run(&c, "media.review", "", question, 200).await;
    assert_eq!(reviewed["result"]["review"]["text"], "无对白。");
    let time = json!({"version":2,"durationMs":700,"tracks":[{"id":"v","kind":"video"}],
        "clips":[{"id":"clip","trackId":"v","kind":"video","nodeId":"n","durationMs":700,"startMs":0}],
        "output":{"width":320,"height":240,"fps":24}});
    w.run(
        &c,
        "canvas.timeline.update",
        "update",
        json!({"canvasId":"c","expectedRevision":1,"timeline":time}),
        200,
    )
    .await;
    let render = w
        .run(
            &c,
            "canvas.timeline.render",
            "render",
            json!({"canvasId":"c","expectedRevision":2}),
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
