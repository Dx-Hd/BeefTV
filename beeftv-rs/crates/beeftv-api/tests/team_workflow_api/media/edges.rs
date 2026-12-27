use super::*;
use std::collections::HashMap;
#[path = "mixed.rs"]
mod mixed;

const CANVAS: &str = "/canvases/edge-test";
const BATCH: &str = "/generation/batch/quote";

pub(super) fn uploads(origin: &str) -> Router {
    let plan = origin.to_string();
    let urls = origin.to_string();
    let data = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
    let received = data.clone();
    let clips = Arc::new(Mutex::new(None::<Bytes>));
    let preview = clips.clone();
    Router::new()
        .route("/v1/media/uploads",post(move|Json(body):Json<Value>|async move{
            let hash=body["sha256"].as_str().unwrap();
            let kind=body["kind"].as_str().unwrap();
            Json(json!({"upload_url":format!("{plan}/blob/{kind}/{hash}"),"ticket":hash}))
        }))
        .route("/blob/{kind}/{hash}",put(move|h:HeaderMap,Path((kind,hash)):Path<(String,String)>,b:Bytes|async move{
            assert!(!h.contains_key("authorization"));
            assert_eq!(hash,hex::encode(Sha256::digest(&b)));
            match kind.as_str(){
                "image"=>assert!(b.as_ref()==png() || b.as_ref()==portrait()),
                "video"=>{
                    assert_eq!(&b[4..8],b"ftyp");
                    *clips.lock().unwrap()=Some(b.clone());
                },
                "audio"=>assert!(b.starts_with(b"RIFF")),
                _=>panic!("意外的素材类型"),
            }
            received.lock().unwrap().insert(hash.clone(),json!({"kind":kind,"sha256":hash,"bytes":b.len(),
                "url":format!("{urls}/file/{kind}?v={hash}")}));
            StatusCode::OK
        }))
        .route("/v1/media/uploads/complete",post(move|Json(body):Json<Value>|async move{
            Json(data.lock().unwrap().remove(body["ticket"].as_str().unwrap()).unwrap())
        }))
        .route("/file/{kind}",get(move |h:HeaderMap,Path(k):Path<String>|async move{
            assert!(!h.contains_key("authorization"));
            let mime=match k.as_str(){"video"=>"video/mp4","audio"=>"audio/mpeg",_=>"image/png"};
            let data=match k.as_str(){
                "video"=>Some(preview.lock().unwrap().clone().unwrap_or_else(||Bytes::from(samples::mp4()))),
                "audio"=>Some(Bytes::from(samples::mp3())),
                _=>None,
            };
            ([("content-type",mime)],data.unwrap_or_else(|| Bytes::from(png())))
        }))
}

fn portrait() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(3, 4)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

async fn blank(f: &Fixture) {
    let v = f.post("/canvases", json!({"document":{"id":"edge-test","title":"测试镜头","revision":0,"nodes":[],"connections":[]}})).await;
    assert_eq!(v["revision"], 1);
}

async fn save(f: &Fixture, revision: i64, nodes: Value, edges: Value) -> Value {
    let saved = f.api(Method::PUT, CANVAS, json!({"revision":revision,"document":{"title":"测试镜头","nodes":nodes,"connections":edges}})).await;
    let doc = f.get(CANVAS).await;
    assert_eq!(doc["revision"], revision + 1);
    assert_eq!(saved["document"]["revision"], doc["revision"]);
    assert_eq!(doc["connections"], edges);
    assert_eq!(doc["nodes"], nodes);
    doc
}

fn output(kind: &str, target: &str) -> Value {
    let mut edge =
        json!({"id":"edge1","fromNodeId":"source","toNodeId":target,"storyboardRowId":"r1"});
    if kind == "script" {
        edge["relation"] = json!("storyboard-output");
        edge["fromHandleId"] = json!("row:r1");
    } else {
        edge["relation"] = json!("batch-output");
    }
    edge
}

#[tokio::test]
async fn output_edges_survive_canvas_roundtrip_without_changing_quote() {
    const FLAG: &str = "BEEFTV_TEST_EDGE_QUOTES";
    let Ok(base) = std::env::var(FLAG) else {
        assert!(
            simulated(
                FLAG,
                "media::edges::output_edges_survive_canvas_roundtrip_without_changing_quote"
            )
            .await
            .is_empty()
        );
        return;
    };
    let f = Fixture::new().await;
    setup(&f, &base).await;
    blank(&f).await;
    let mut cases = Vec::new();
    let body = json!({"canvasId":"edge-test","items":[{"nodeId":"still","count":1}]});
    for ty in ["script", "batch-table"] {
        let nodes = json!([{"id":"source","type":ty,"metadata":{}},draft("still")]);
        for edges in [json!([]), json!([output(ty, "still")]), json!([])] {
            let doc = save(&f, cases.len() as i64 + 1, nodes.clone(), edges.clone()).await;
            let (status, reply) = f.call(Method::POST, BATCH, body.clone()).await;
            let data = &reply["data"];
            let points = data["totalPoints"].as_i64();
            let balance = f.balance().await;
            eprintln!(
                "{ty} revision={} edges={} saved=200 quote={} msg={} points={points:?} balance={balance}",
                doc["revision"],
                edges.as_array().unwrap().len(),
                status.as_u16(),
                reply["msg"]
            );
            cases.push((status, points, balance));
            if status.is_success() {
                assert_eq!(data["canvasRevision"], doc["revision"]);
                let q = &data["items"][0]["quote"];
                assert_eq!(q["pricing"]["referenceImages"], 0);
                assert!(
                    q.get("referenceNodeIds").is_none() && q.get("promptFingerprint").is_none()
                );
                assert_eq!(
                    q,
                    &f.post(
                        "/generation/quote",
                        json!({"canvasId":"edge-test","nodeId":"still"})
                    )
                    .await
                );
            }
        }
    }
    f.close().await;
    assert_eq!(cases, vec![(StatusCode::OK, Some(7), 100); 6]);
}

#[tokio::test]
#[ignore = "requires Bun and installed web dependencies"]
async fn web_storyboard_and_batch_execute_on_team_router() {
    const FLAG: &str = "BEEFTV_TEST_EDGE_WEB";
    let Ok(base) = std::env::var(FLAG) else {
        let mut sent = simulated(
            FLAG,
            "media::edges::web_storyboard_and_batch_execute_on_team_router",
        )
        .await;
        assert_eq!(sent.len(), 4);
        sent.sort_by_key(|v| v["input"]["references"].as_array().map_or(0, Vec::len));
        assert!(sent[0]["input"].get("references").is_none());
        for request in &sent[1..3] {
            let refs = request["input"]["references"].as_array().unwrap();
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0]["role"], "reference");
            assert_eq!(refs[0]["kind"], "image");
        }
        let actor = &sent[3]["input"];
        assert!(actor["prompt"].as_str().unwrap().contains("短发"));
        assert_eq!(actor["references"].as_array().unwrap().len(), 2);
        for (item, bytes) in actor["references"]
            .as_array()
            .unwrap()
            .iter()
            .zip([png(), portrait()])
        {
            assert!(
                item["url"]
                    .as_str()
                    .unwrap()
                    .ends_with(&hex::encode(Sha256::digest(bytes)))
            );
        }
        return;
    };
    let f = Fixture::new().await;
    setup(&f, &base).await;
    create_source(&f).await;
    seed_media(&f, &f.team, "portrait", "image/png", &portrait()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = f.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let bun = std::env::var_os("BEEFTV_TEST_BUN").unwrap_or_else(|| "bun".into());
    let status = tokio::process::Command::new(bun)
        .current_dir("../../../web")
        .arg("test/fixtures/team-generation-edges.ts")
        .env("BEEFTV_EDGE_TEST_ORIGIN", &origin)
        .env("BEEFTV_EDGE_TEST_SESSION", &f.token)
        .kill_on_drop(true)
        .status()
        .await;
    server.abort();
    let balance = f.balance().await;
    eprintln!("Web team balance={balance}");
    f.close().await;
    assert!(
        status
            .expect("请将 BEEFTV_TEST_BUN 设为 Bun 可执行文件路径")
            .success()
    );
    assert_eq!(balance, 70);
}

fn confirmed(q: &Value) -> Value {
    json!({"canvasId":q["canvasId"],"canvasRevision":q["canvasRevision"],"operationId":"edge-test-submit",
        "items":q["items"].as_array().unwrap().iter().map(|i|{
            let quote=&i["quote"];
            let mut input=json!({"nodeId":quote["nodeId"],"count":i["count"],
                "configRevision":quote["configRevision"],"rateRevision":quote["pricing"]["rateRevision"]});
            if let Some(sig)=quote.get("promptFingerprint") {input["promptFingerprint"]=sig.clone();}
            input
        }).collect::<Vec<_>>()})
}

#[tokio::test]
async fn invalid_or_unauthorized_references_never_reserve_points() {
    const FLAG: &str = "BEEFTV_TEST_EDGE_INVALID";
    let Ok(base) = std::env::var(FLAG) else {
        assert!(
            simulated(
                FLAG,
                "media::edges::invalid_or_unauthorized_references_never_reserve_points"
            )
            .await
            .is_empty()
        );
        return;
    };
    let f = Fixture::new().await;
    setup(&f, &base).await;
    create_source(&f).await;
    blank(&f).await;
    let outside = create_team(&f.app, &f.owner, "独立团队").await;
    let other = request(&f.app, Method::GET, "/api/team/me", &outside, None)
        .await
        .1;
    seed_media(
        &f,
        other["data"]["teamId"].as_str().unwrap(),
        "other-photo",
        "image/png",
        &png(),
    )
    .await;
    let invite = f
        .post("/invitations", json!({"role":"viewer","hours":1}))
        .await;
    let viewer = support::register(&f.app, "reviewer").await;
    let joined = request(
        &f.app,
        Method::POST,
        "/api/team/account/join",
        &viewer,
        Some(json!({"invitation":invite["code"]})),
    )
    .await
    .1;
    let viewer = joined["data"]["session"].as_str().unwrap();
    let sheet = json!({"id":"source","type":"script","metadata":{}});
    let mut photo =
        json!({"id":"photo","type":"image","metadata":{"storageKey":"resource:source"}});
    let tagged = json!({"id":"asset","fromNodeId":"photo","toNodeId":"still","relation":"storyboard-asset-reference","storyboardRowId":"r1"});
    let edges = json!([output("script", "still"), tagged]);
    let request_body = |id: &str| json!({"canvasId":id,"items":[{"nodeId":"still","count":1}]});
    let body = request_body("edge-test");
    let saved = save(&f, 1, json!([sheet, photo, draft("still")]), edges.clone()).await;
    let quote = f.post(BATCH, body.clone()).await;
    assert_eq!(
        quote["items"][0]["quote"]["referenceNodeIds"],
        json!(["photo"])
    );
    let submit = confirmed(&quote);
    let send = "/generation/batch/submit";
    for (token, status) in [("", 401), (viewer, 403), (outside.as_str(), 404)] {
        for (path, payload) in [(BATCH, &body), (send, &submit)] {
            let (actual, _) = request(
                &f.app,
                Method::POST,
                &format!("/api/team{path}"),
                token,
                Some(payload.clone()),
            )
            .await;
            assert_eq!(actual.as_u16(), status);
        }
    }
    let mut changed = submit.clone();
    changed["items"][0]["promptFingerprint"] = json!("0".repeat(64));
    assert_eq!(
        f.call(Method::POST, send, changed).await.0,
        StatusCode::CONFLICT
    );
    for (path, mut forged) in [(BATCH, body.clone()), (send, submit.clone())] {
        forged["items"][0]["referenceNodeIds"] = json!([]);
        assert_eq!(
            f.call(Method::POST, path, forged).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 3)
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)
        .unwrap();
    seed_media(&f, &f.team, "not-a-mask", "image/jpeg", &jpeg.into_inner()).await;
    for (id, mask, source, status) in [
        (
            "wrong-mask-format",
            json!("mask"),
            json!({"type":"image","metadata":{"storageKey":"resource:not-a-mask"}}),
            400,
        ),
        (
            "other-mask",
            json!("mask"),
            json!({"type":"image","metadata":{"storageKey":"resource:other-photo"}}),
            403,
        ),
        (
            "text-mask",
            json!("mask"),
            json!({"type":"text","metadata":{"content":"不是蒙版"}}),
            400,
        ),
        (
            "table-mask",
            json!("source"),
            json!({"type":"image","metadata":{}}),
            400,
        ),
        (
            "bad-mask-id",
            json!(42),
            json!({"type":"image","metadata":{}}),
            400,
        ),
    ] {
        let mut target = draft("still");
        target["metadata"]["imageMaskNodeId"] = mask;
        let mut source = source;
        source["id"] = json!("mask");
        f.create_canvas(
            id,
            json!({"nodes":[sheet,source,target,photo],"connections":edges}),
        )
        .await;
        assert_eq!(
            f.call(Method::POST, BATCH, request_body(id))
                .await
                .0
                .as_u16(),
            status,
            "{id}"
        );
    }
    photo["metadata"]["storageKey"] = json!("resource:other-photo");
    let unauthorized =
        json!({"revision":2,"document":{"nodes":[sheet,photo,draft("still")],"connections":edges}});
    assert_eq!(
        f.call(Method::PUT, CANVAS, unauthorized).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.get(CANVAS).await, saved);

    // 直接构造历史文档，验证即使资源在保存后失效，报价和提交仍分别验证权限。
    let mut fake = tagged.clone();
    fake["relation"] = json!("storyboard-output");
    for (id, ty, meta, edge, status) in [
        (
            "foreign",
            "image",
            json!({"storageKey":"resource:other-photo"}),
            tagged.clone(),
            403,
        ),
        (
            "hidden",
            "image",
            json!({"storageKey":"resource:other-photo"}),
            fake.clone(),
            400,
        ),
        (
            "missing",
            "image",
            json!({"storageKey":"resource:gone"}),
            tagged.clone(),
            403,
        ),
        ("empty", "image", json!({}), tagged.clone(), 400),
        (
            "pending",
            "image",
            json!({"storageKey":"resource:source","taskStatus":"queued"}),
            tagged.clone(),
            409,
        ),
        (
            "wrong-kind",
            "video",
            json!({"storageKey":"resource:source"}),
            tagged.clone(),
            403,
        ),
        ("unlinked", "script", json!({}), tagged, 400),
        (
            "forged",
            "script",
            json!({"storageKey":"resource:other-photo"}),
            fake.clone(),
            400,
        ),
        ("wrong-table", "batch-table", json!({}), fake.clone(), 400),
        (
            "hidden-card",
            "script",
            json!({"workflowKind":"character"}),
            fake,
            400,
        ),
    ] {
        f.create_canvas(
            id,
            json!({"nodes":[sheet,draft("still"),{"id":"photo","type":ty,"metadata":meta}],
            "connections":[output("script","still"),edge]}),
        )
        .await;
        let mut request = submit.clone();
        request["canvasId"] = json!(id);
        request["canvasRevision"] = json!(1);
        for (path, payload) in [(BATCH, request_body(id)), (send, request)] {
            let (actual, reply) = f.call(Method::POST, path, payload).await;
            assert_eq!(actual.as_u16(), status, "{id} {path} {reply}");
        }
    }
    assert_eq!(f.balance().await, 100);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM dxtv_team_generation_charges")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    eprintln!(
        "Rejected invalid references, permission failures and tampered inputs: charges={count}, balance=100"
    );
    f.close().await;
}
