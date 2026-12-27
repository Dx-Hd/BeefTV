use super::*;
use axum::{
    body::Bytes,
    extract::Path,
    http::HeaderMap,
    routing::{get, post, put},
};
use beeftv_core::crypto;
use beeftv_domain::pricing::Kind;
use sha2::{Digest, Sha256};

pub(super) fn png() -> Vec<u8> {
    let mut data = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut data, image::ImageFormat::Png)
        .unwrap();
    data.into_inner()
}
async fn setup(f: &Fixture, base: &str) {
    assert!(base.starts_with("http://127.0.0.1:"));
    assert_eq!(connection::origin().unwrap(), base);
    let dir = connection::system_dir(f.db.data_dir());
    std::fs::create_dir_all(&dir).unwrap();
    let mut snapshot = connection::Snapshot {
        authorization_origin: base.into(),
        provider_base_url: base.into(),
        market: "enterprise".into(),
        group: "enterprise".into(),
        token_id: "14".into(),
        account: json!({"id":"32"}),
        acked: true,
        encrypted_api_key: crypto::encrypt(&dir, "test-team-provider").unwrap(),
        ..connection::Snapshot::empty("connected")
    };
    let (fp, target) = snapshot.credential(&dir).unwrap().fingerprints();
    snapshot.catalog = Some(
        json!({"connectionFingerprint":fp,"targetFingerprint":target,
        "models":[{"id":"draw","capability":"image","protocol":"openai-image"},{"id":"motion","capability":"video","protocol":"newapi"},
        {"id":"voice","capability":"audio","protocol":"openai-audio"}]}),
    );
    snapshot.store(&dir, 0).unwrap();
    for (kind, row) in [
        (
            Kind::Image,
            json!({"modelKey":"beeftv::draw","size":"1024x1024","quality":"high","pointsPerImage":7,"apiCostMicros":12,"allowReferenceImage":true}),
        ),
        (
            Kind::Video,
            json!({"modelKey":"beeftv::motion","resolution":"720p","pointsPerSecond":3,"apiCostMicros":5,"allowImageReferences":true}),
        ),
        (
            Kind::Audio,
            json!({"modelKey":"beeftv::voice","format":"mp3","voice":"alice","pointsPerThousand":500,"apiCostMicrosPerThousand":20}),
        ),
        (
            Kind::Upscale,
            json!({"mediaType":"image","mode":"precision","model":"Standard V2","scale":2,"outputFormat":"png","maxSourcePixels":100,"pointsPerUnit":9,"apiCostMicros":42}),
        ),
    ] {
        kind.save(&f.db, &f.member, &json!({"revision":0,"items":[row]}))
            .await
            .unwrap_or_else(|e| panic!("{} {e}", kind.label()));
    }
}

async fn done(f: &Fixture, path: &str) -> Value {
    for _ in 0..250 {
        let v = f.get(path).await;
        if matches!(
            v["taskStatus"].as_str(),
            Some("failed" | "succeeded" | "cancelled")
        ) && (v["taskStatus"] != "succeeded" || v["charge"]["status"] == "settled")
        {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
    panic!("任务未完成 {}", f.get(path).await)
}

fn draft(id: &str) -> Value {
    json!({"id":id,"type":"image","metadata":{"model":"beeftv::draw","quality":"high","size":"1024x1024","prompt":"场景"}})
}
async fn exercise_generation(f: &Fixture) {
    f.create_canvas("frames",json!({"nodes":[draft("still"),draft("later"),
        {"id":"clip","type":"video","metadata":{"model":"beeftv::motion","vquality":"720p","size":"16:9","prompt":"运动","seconds":"2","generateAudio":false}},
        {"id":"speech","type":"audio","metadata":{"model":"beeftv::voice","audioVoice":"alice","audioFormat":"mp3","prompt":"你好呀"}}],
        "connections":[]})).await;
    let batch = json!({"canvasId":"frames","items":[{"nodeId":"still","count":2},{"nodeId":"clip","count":1},{"nodeId":"speech","count":1}]});
    let q = f.post("/generation/batch/quote", batch.clone()).await;
    assert_eq!(q["totalPoints"], 22);
    assert!(!q.to_string().contains("apiCost"));
    let mut submit = batch;
    submit["operationId"] = json!("concurrent-produce");
    submit["canvasRevision"] = json!(1);
    for (item, quoted) in submit["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(q["items"].as_array().unwrap())
    {
        item["rateRevision"] = quoted["quote"]["pricing"]["rateRevision"].clone();
        item["configRevision"] = quoted["quote"]["configRevision"].clone();
    }
    let mut stale = submit.clone();
    stale["items"][2]["rateRevision"] = json!(8);
    let path = "/generation/batch/submit";
    assert_eq!(
        f.call(Method::POST, path, stale.clone()).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.balance().await, 100);
    let (a, b) = tokio::join!(f.post(path, submit.clone()), f.post(path, submit.clone()));
    assert_ne!(a["replayed"], b["replayed"]);
    assert_eq!(a["charges"].as_array().unwrap().len(), 4);
    assert_eq!(a["charges"][0]["id"], b["charges"][0]["id"]);
    assert_eq!(
        f.call(Method::POST, path, stale).await.0,
        StatusCode::CONFLICT
    );
    for item in a["charges"].as_array().unwrap() {
        let v = done(
            f,
            &format!("/generation/task/{}", item["taskId"].as_str().unwrap()),
        )
        .await;
        assert_eq!(v["taskStatus"], "succeeded", "{v}");
        assert_eq!(v["charge"]["status"], "settled");
        assert!(v.get("result").is_none());
    }
    let c = repo::get_canvas_project(f.db.pool(), &f.team, "frames")
        .await
        .unwrap()
        .unwrap();
    let doc: Value = serde_json::from_str(&c.payload_json).unwrap();
    let mut found = 0;
    for n in doc["nodes"].as_array().unwrap() {
        if n["id"] == "later" {
            continue;
        }
        assert!(
            n["metadata"]["storageKey"]
                .as_str()
                .unwrap()
                .starts_with("resource:")
        );
        found += 1;
    }
    assert_eq!(found, 4);
    assert_eq!(f.balance().await, 78);
    let other = create_team(&f.app, &f.owner, "另一组").await;
    let uri = format!(
        "/api/team/generation/{}",
        a["charges"][0]["id"].as_str().unwrap()
    );
    assert_eq!(
        request(&f.app, Method::GET, &uri, &other, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.get(uri.strip_prefix("/api/team").unwrap()).await["charge"]["status"],
        "settled"
    );
    let q = f
        .post(
            "/generation/quote",
            json!({"canvasId":"frames","nodeId":"later"}),
        )
        .await;
    let single = json!({"canvasId":"frames","nodeId":"later","operationId":"single","canvasRevision":q["canvasRevision"],
        "rateRevision":q["pricing"]["rateRevision"],"configRevision":q["configRevision"]});
    let charge = f.post("/generation/submit", single.clone()).await;
    let status = done(
        f,
        &format!(
            "/generation/task/{}",
            charge["charge"]["taskId"].as_str().unwrap()
        ),
    )
    .await;
    assert_eq!(status["charge"]["status"], "settled", "{status}");
    assert_eq!(f.post("/generation/submit", single).await["replayed"], true);
    assert_eq!(f.balance().await, 71);
}

async fn verify_frames_and_cancellation(f: &Fixture) {
    let src =
        |id: &str| json!({"id":id,"type":"image","metadata":{"storageKey":"resource:source"}});
    let motion = |id: &str, extra: Value| {
        let mut meta = json!({"model":"beeftv::motion","vquality":"720p","size":"16:9","prompt":"穿过山谷","seconds":"4","generateAudio":false});
        meta.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({"id":id,"type":"video","metadata":meta})
    };
    f.create_canvas("story-film",json!({"nodes":[src("a"),src("b"),draft("stop"),
        motion("start",json!({"videoStartFrameNodeId":"a"})),
        motion("ordered",json!({"videoReferenceOrder":["b","a"],"videoEditOperation":"image_to_video",
            "videoStartFrameNodeId":"b","videoEndFrameNodeId":"a","videoMiddleFrameNodeId":"b","videoMiddleFrameTime":2}))],
        "connections":[{"fromNodeId":"a","toNodeId":"start"},{"fromNodeId":"a","toNodeId":"ordered"},{"fromNodeId":"b","toNodeId":"ordered"}]})).await;
    let quote = |id: &str| {
        f.post(
            "/generation/quote",
            json!({"canvasId":"story-film","nodeId":id}),
        )
    };
    let simple = quote("start").await;
    assert_eq!(simple["firstFrameNodeId"], "a");
    assert!(simple.get("videoFramePlan").is_none());
    let custom = quote("ordered").await;
    assert!(custom.get("firstFrameNodeId").is_none());
    let refs = &custom["videoFramePlan"]["references"];
    assert_eq!(refs[0]["nodeId"], "b");
    assert_eq!(refs[1]["role"], "middle_frame");
    assert_eq!(refs[2]["nodeId"], "a");
    assert_eq!(custom["pricing"]["referenceImages"], 3);
    f.worker.shutdown();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let q = quote("stop").await;
    let accepted=f.post("/generation/submit",json!({"operationId":"cancel-queued","canvasId":"story-film","nodeId":"stop",
        "canvasRevision":1,"rateRevision":q["pricing"]["rateRevision"],"configRevision":q["configRevision"]})).await;
    let id = accepted["charge"]["taskId"].as_str().unwrap();
    assert_eq!(f.balance().await, 46);
    for _ in 0..2 {
        let resp = f
            .post(&format!("/generation/task/{id}/cancel"), Value::Null)
            .await;
        assert_eq!(resp["charge"]["status"], "refunded", "{resp}");
        assert_eq!(resp["taskStatus"], "cancelled");
        assert_eq!(f.balance().await, 53);
    }
    let c = repo::get_canvas_project(f.db.pool(), &f.team, "story-film")
        .await
        .unwrap()
        .unwrap();
    let doc: Value = serde_json::from_str(&c.payload_json).unwrap();
    assert_eq!(doc["nodes"][2]["metadata"]["taskStatus"], "cancelled");
}

async fn exercise_upscale(f: &Fixture) {
    let store = LocalResourceStore::from_data_dir(f.db.data_dir());
    let stored = store
        .put_bytes(
            &f.team,
            "source",
            Some("ref.png"),
            Some("image/png"),
            &png(),
        )
        .await
        .unwrap();
    repo::create_resource(
        f.db.pool(),
        &f.team,
        repo::CreateResourceInput {
            id: Some("source".to_string()),
            kind: "image".into(),
            provider: "local".into(),
            object_key: stored.object_key,
            public_url: String::new(),
            mime_type: "image/png".into(),
            size: stored.size,
            width: 999,
            height: 999,
            duration_ms: 0,
            etag: stored.etag,
        },
    )
    .await
    .unwrap();
    let mut doc = json!({"nodes":[{"id":"src","type":"image","metadata":{"storageKey":"resource:source"}}],"connections":[]});
    let mut req = json!({"canvasId":"restore","items":[]});
    for i in 0..3 {
        let p = format!("proc{i}");
        let out = format!("out{i}");
        doc["nodes"].as_array_mut().unwrap().extend([
            json!({"id":p,"type":"upscale","metadata":{"upscale":{"channelId":"beeftv","scale":2,
            "image":{"mode":"precision","model":"Standard V2","outputFormat":"png"}}}}),
            json!({"id":out,"type":"image","metadata":{}}),
        ]);
        doc["connections"].as_array_mut().unwrap().extend([
            json!({"fromNodeId":"src","toNodeId":p}),
            json!({"fromNodeId":p,"toNodeId":out}),
        ]);
        req["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"processorNodeId":p,"sourceNodeId":"src","outputNodeId":out}));
    }
    f.create_canvas("restore", doc).await;
    let q = f.post("/upscale/batch/quote", req.clone()).await;
    assert_eq!(q["totalPoints"], 27);
    assert_eq!(q["items"][0]["pricing"]["sourceWidth"], 4);
    req["canvasRevision"] = json!(1);
    req["operationId"] = json!("enhance-three");
    for i in 0..3 {
        req["items"][i]["quoteHash"] = q["items"][i]["quoteHash"].clone();
        req["items"][i]["rateRevision"] = q["items"][i]["pricing"]["rateRevision"].clone();
    }
    let mut bad = req.clone();
    bad["items"][1]["quoteHash"] = json!("bad");
    assert_eq!(
        f.call(Method::POST, "/upscale/batch/submit", bad).await.0,
        StatusCode::CONFLICT
    );
    let v = f.post("/upscale/batch/submit", req.clone()).await;
    let replay = f.get("/upscale/batch/by-operation/enhance-three").await;
    assert_eq!(replay["charges"][0]["taskId"], v["charges"][0]["taskId"]);
    let path = |i: usize| {
        format!(
            "/upscale/task/{}",
            v["charges"][i]["taskId"].as_str().unwrap()
        )
    };
    assert_eq!(done(f, &path(0)).await["charge"]["status"], "settled");
    let failed = done(f, &path(1)).await;
    assert_eq!(failed["charge"]["status"], "refunded", "{failed}");
    let pending = done(f, &path(2)).await;
    assert_eq!(pending["outcome"]["phase"], "retrievable", "{pending}");
    assert_eq!(pending["charge"]["status"], "reserved");
    f.post(&format!("{}/recover", path(2)), json!({})).await;
    assert_eq!(done(f, &path(2)).await["charge"]["status"], "settled");
    assert_eq!(f.post("/upscale/batch/submit", req).await["replayed"], true);
    assert_eq!(f.balance().await, 53);
}

#[tokio::test]
async fn generation_and_upscale_use_real_receipts_and_one_reservation_per_output() {
    const FLAG: &str = "BEEFTV_TEAM_MEDIA_FIXTURE";
    if let Ok(base) = std::env::var(FLAG) {
        let f = Fixture::new().await;
        setup(&f, &base).await;
        exercise_generation(&f).await;
        exercise_upscale(&f).await;
        verify_frames_and_cancellation(&f).await;
        f.close().await;
        return;
    }
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let submitted = log.clone();
    let upload = base.clone();
    let complete = base.clone();
    let endpoint = base.clone();
    let retry = base.clone();
    let upstream=Router::new()
        .route("/v1/models",get(||async{([("x-beefapi-media-protocol","managed-media-v1")],Json(json!({"media_protocol":{
            "version":"managed-media-v1","task_submit_url":"/v1/media/tasks","task_query_url_template":"/v1/media/tasks/{task_ref}",
            "uploads_url":"/v1/media/uploads","supported_media_types":["image","video","audio","upscale"]}})))}))
        .route("/v1/media/uploads",post(move||async move{Json(json!({"upload_url":format!("{upload}/blob"),"ticket":"current"}))}))
        .route("/blob",put(|h:HeaderMap,b:Bytes|async move{
            assert!(!h.contains_key("authorization"));
            assert_eq!(b.as_ref(),&png());
            StatusCode::OK
        }))
        .route("/v1/media/uploads/complete",post(move||async move{Json(json!({"url":format!("{complete}/file/image"),
            "sha256":hex::encode(Sha256::digest(png())),"kind":"image","bytes":png().len()}))}))
        .route("/v1/media/tasks",post(move|h:HeaderMap,Json(v):Json<Value>|async move{
            assert_eq!(h["authorization"],"Bearer test-team-provider");
            assert_eq!(h["idempotency-key"],v["task_ref"].as_str().unwrap());
            let k=v["media_type"].as_str().unwrap();
            let mut logs=submitted.lock().unwrap();
            let ups=logs.iter().filter(|s:&&String|s.as_str()=="upscale").count();
            logs.push(k.to_owned());
            let mut res=json!({"task_ref":v["task_ref"],"media_type":k,"status":"completed","outputs":[{"kind":k,"url":format!("{endpoint}/file/{k}")}]});
            if k=="upscale"{
                assert_eq!(v["input"]["references"][0]["role"],"source");
                assert_eq!(v["options"]["upscale_factor"],2);
                res["outputs"][0]=json!({"kind":"image","url":format!("{endpoint}/file/image")});
                if ups==1{res["status"]=json!("failed");res["billing_state"]=json!("refunded");}
                if ups==2{return (StatusCode::BAD_GATEWAY,Json(json!({})))}
            }
            (StatusCode::OK,Json(res))
        }))
        .route("/v1/media/tasks/{id}",get(move|Path(id):Path<String>|async move{
            Json(json!({"task_ref":id,"media_type":"upscale","status":"completed","outputs":[{"kind":"image","url":format!("{retry}/file/image")}]}))
        }))
        .route("/file/{kind}",get(|h:HeaderMap,Path(k):Path<String>|async move{
            assert!(!h.contains_key("authorization"));
            let mime=match k.as_str(){"video"=>"video/mp4","audio"=>"audio/mpeg",_=>"image/png"};
            ([("content-type",mime)],png())
        }));
    let handle = tokio::spawn(async move { axum::serve(socket, upstream).await.unwrap() });
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "media::generation_and_upscale_use_real_receipts_and_one_reservation_per_output",
            "--nocapture",
        ])
        .env(FLAG, &base)
        .env("BEEFTV_ENTERPRISE_TEST_ORIGIN", &base)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    handle.abort();
    assert!(status.success());
    let mut sent = log.lock().unwrap().clone();
    sent.sort();
    assert_eq!(
        sent,
        [
            "audio", "image", "image", "image", "upscale", "upscale", "upscale", "video"
        ]
    );
}
