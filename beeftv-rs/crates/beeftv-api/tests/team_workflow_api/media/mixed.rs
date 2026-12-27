use super::*;

async fn mixed_assets(f: &Fixture) {
    create_source(f).await;
    seed_media(f, &f.team, "portrait", "image/png", &portrait()).await;
    let audio = f.db.data_dir().join("sample.wav");
    let video = f.db.data_dir().join("sample.mp4");
    let produced = tokio::process::Command::new(beeftv_media::ffmpeg::resolve_ffmpeg().unwrap())
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=64x64:r=10:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:sample_rate=16000:duration=1",
            "-map",
            "0:v",
            "-threads",
            "1",
            "-c:v",
            "libx264",
        ])
        .arg(&video)
        .args(["-map", "1:a", "-ac", "1"])
        .arg(&audio)
        .status()
        .await
        .unwrap();
    assert!(produced.success());
    for (id, mime, path) in [("clip", "video/mp4", video), ("sound", "audio/wav", audio)] {
        seed_media(f, &f.team, id, mime, &tokio::fs::read(path).await.unwrap()).await;
    }
}

fn document() -> (Value, Value) {
    let mut image = draft("image");
    image["metadata"]["imageMaskNodeId"] = json!("mask");
    let nodes = json!([
        {"id":"table","type":"batch-table","metadata":{}},
        {"id":"source","type":"script","metadata":{}},
        {"id":"first","type":"image","metadata":{"storageKey":"resource:source"}},
        {"id":"last","type":"image","metadata":{"storageKey":"resource:portrait"}},
        {"id":"mask","type":"image","metadata":{"storageKey":"resource:portrait"}},
        {"id":"in-audio","type":"audio","metadata":{"storageKey":"resource:sound"}},
        {"id":"in-video","type":"video","metadata":{"storageKey":"resource:clip"}},
        image,
        {"id":"film","type":"video","metadata":{"model":"beeftv::motion","vquality":"720p","size":"16:9","prompt":"镜头推进",
            "seconds":"4","generateAudio":false,"videoStartFrameNodeId":"first","videoEndFrameNodeId":"last",
            "videoEditOperation":"image_to_video","videoReferenceOrder":["first","last","in-audio","in-video"]}}
    ]);
    let edges = json!([
        {"id":"row","fromNodeId":"table","toNodeId":"image","relation":"batch-output","storyboardRowId":"r2"},
        {"id":"mask","fromNodeId":"mask","toNodeId":"image"},
        {"id":"background","fromNodeId":"first","toNodeId":"image"},
        output("script","film"),
        {"id":"end","fromNodeId":"last","toNodeId":"film","relation":"storyboard-asset-reference","storyboardRowId":"r1"},
        {"id":"movie","fromNodeId":"in-video","toNodeId":"film"},
        {"id":"sound","fromNodeId":"in-audio","toNodeId":"film"},
        {"id":"start","fromNodeId":"first","toNodeId":"film"}
    ]);
    (nodes, edges)
}

fn assert_uploads(request: &Value, expected: &[(&str, &str)]) {
    let refs = request["input"]["references"].as_array().unwrap();
    assert_eq!(refs.len(), expected.len());
    for (reference, (kind, role)) in refs.iter().zip(expected) {
        assert_eq!(reference["kind"], *kind);
        assert_eq!(reference["role"], *role);
        if *kind == "image" {
            let bytes = match *role {
                "reference" | "first_frame" => png(),
                _ => portrait(),
            };
            assert!(
                reference["url"]
                    .as_str()
                    .unwrap()
                    .ends_with(&hex::encode(Sha256::digest(bytes)))
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires FFmpeg with lavfi and libx264"]
async fn mask_frames_video_and_audio_keep_quoted_roles_through_delivery() {
    const FLAG: &str = "BEEFTV_TEST_EDGE_MIXED";
    let Ok(base) = std::env::var(FLAG) else {
        let received = simulated(
            FLAG,
            "media::edges::mixed::mask_frames_video_and_audio_keep_quoted_roles_through_delivery",
        )
        .await;
        assert_eq!(received.len(), 2);
        let image = received
            .iter()
            .find(|v| v["media_type"] == "image")
            .unwrap();
        let video = received
            .iter()
            .find(|v| v["media_type"] == "video")
            .unwrap();
        assert_uploads(image, &[("image", "reference"), ("image", "mask")]);
        assert_uploads(
            video,
            &[
                ("image", "first_frame"),
                ("image", "last_frame"),
                ("audio", "reference"),
                ("video", "reference"),
            ],
        );
        return;
    };
    let f = Fixture::new().await;
    setup(&f, &base).await;
    mixed_assets(&f).await;
    blank(&f).await;
    let (nodes, edges) = document();
    save(&f, 1, nodes, edges.clone()).await;
    let body = json!({"canvasId":"edge-test","items":[{"nodeId":"image","count":1},{"nodeId":"film","count":1}]});
    let quote = f.post(BATCH, body).await;
    let image = &quote["items"][0]["quote"];
    let video = &quote["items"][1]["quote"];
    assert_eq!(image["referenceNodeIds"], json!(["first"]));
    assert_eq!(image["maskNodeId"], "mask");
    assert_eq!(image["pricing"]["points"], 11);
    assert_eq!(video["pricing"]["points"], 12);
    assert_eq!(quote["totalPoints"], 23);
    for (field, count) in [
        ("referenceImages", 2),
        ("referenceAudios", 1),
        ("referenceVideos", 1),
    ] {
        assert_eq!(video["pricing"][field], count);
    }
    assert_eq!(video["videoFramePlan"]["frameRoles"], "first,last");
    let submission = confirmed(&quote);
    let send = "/generation/batch/submit";
    let mut stale = submission.clone();
    stale["items"][1]["promptFingerprint"] = json!("0".repeat(64));
    assert_eq!(
        f.call(Method::POST, send, stale).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.balance().await, 100);
    let charged = f.post(send, submission.clone()).await;
    for entry in charged["charges"].as_array().unwrap() {
        let id = entry["taskId"].as_str().unwrap();
        let receipt = done(&f, &format!("/generation/task/{id}")).await;
        assert_eq!(receipt["charge"]["status"], "settled", "{receipt}");
        let snapshot:String=sqlx::query_scalar("SELECT media_reference_snapshot FROM dxtv_team_generation_charges WHERE task_id=? AND team_id=?")
            .bind(id).bind(&f.team).fetch_one(f.db.pool()).await.unwrap();
        let frozen: Value = serde_json::from_str(&snapshot).unwrap();
        if entry["nodeId"] == "film" {
            assert_eq!(frozen, video["videoFramePlan"]["references"]);
        } else {
            assert_eq!(frozen[0]["nodeId"], image["referenceNodeIds"][0]);
            assert_eq!(frozen[1]["nodeId"], image["maskNodeId"]);
        }
    }
    let final_doc = f.get(CANVAS).await;
    assert_eq!(final_doc["connections"], edges);
    for target in ["image", "film"] {
        let node = final_doc["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == target)
            .unwrap();
        let key = node["metadata"]["storageKey"]
            .as_str()
            .unwrap()
            .strip_prefix("resource:")
            .unwrap();
        let media = repo::get_resource(f.db.pool(), &f.team, key)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            media.kind,
            if target == "image" { "image" } else { "video" }
        );
    }
    assert_eq!(f.post(send, submission).await["replayed"], true);
    assert_eq!(f.balance().await, 77);
    eprintln!("Mask=11 frames+audio+video=12 settled=2 balance=77");
    f.close().await;
}
