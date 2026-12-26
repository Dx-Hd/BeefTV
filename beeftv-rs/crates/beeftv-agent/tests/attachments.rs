use axum::{Json, Router, extract::DefaultBodyLimit, routing::post};
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_agent::attachments::{Prepared, prepare, stream, validate_message};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::{ffmpeg, probe, storage::LocalResourceStore};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::client::{ChatMessage, SafeHttpClient, TextGenerationRequest};
use serde_json::{Value, json};
use std::io::Cursor;
use tokio::sync::mpsc;
use uuid::Uuid;

const OWNER: &str = "creator";

struct Fixture {
    db: Database,
    ops: WorkspaceOps,
}
impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-attachments-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let ops = WorkspaceOps::new(db.clone(), OWNER.into(), None);
        Self { db, ops }
    }
    async fn canvas(&self, owner: &str, key: &str, nodes: Value) {
        repo::create_canvas_project(
            self.db.pool(),
            owner,
            Some(key.into()),
            "参考画布".into(),
            json!({"nodes":nodes,"connections":[]}).to_string(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
    }
    async fn asset(&self, owner: &str, key: &str, kind: &str, data: Value) {
        repo::upsert_asset(
            self.db.pool(),
            owner,
            key,
            kind.into(),
            "material".into(),
            "confirmed".into(),
            format!("素材 {key}"),
            String::new(),
            String::new(),
            json!({"id":key,"kind":kind,"data":data,"channel":{"apiKey":"do-not-include"}})
                .to_string(),
        )
        .await
        .unwrap();
    }
    async fn resource(&self, owner: &str, key: &str, kind: &str, mime: &str, bytes: &[u8]) {
        let store = LocalResourceStore::from_data_dir(self.db.data_dir());
        let stored = store
            .put_bytes(owner, key, None, Some(mime), bytes)
            .await
            .unwrap();
        repo::create_resource(
            self.db.pool(),
            owner,
            repo::CreateResourceInput {
                id: Some(key.into()),
                kind: kind.into(),
                provider: "local".into(),
                object_key: stored.object_key,
                public_url: "https://example.invalid/?token=do-not-include".into(),
                mime_type: mime.into(),
                size: stored.size,
                width: 0,
                height: 0,
                duration_ms: 0,
                etag: stored.etag,
            },
        )
        .await
        .unwrap();
    }
    async fn images(&self) {
        self.resource(OWNER, "red", "image", "image/png", &png(50))
            .await;
        self.resource(OWNER, "green", "image", "image/png", &png(180))
            .await;
        self.asset(
            OWNER,
            "upload",
            "image",
            json!({"storageKey":"resource:red","dataUrl":"/api/resources/red/file"}),
        )
        .await;
        self.asset(
            OWNER,
            "text",
            "text",
            json!({"content":"参考台词，雨停了。"}),
        )
        .await;
        self.canvas(OWNER,"current",json!([{"type":"image","id":"node","title":"图片","metadata":{"storageKey":"resource:green"}}])).await;
        self.canvas(OWNER,"story",json!([{"type":"text","id":"script","title":"草稿","metadata":{"content":"桥边的老人","credentials":"never-send"}}])).await;
    }
    async fn close(self) {
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap();
    }
}

fn png(level: u8) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    let pixels = image::RgbImage::from_pixel(9, 6, image::Rgb([level, 50, 0]));
    pixels
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

fn image_asset() -> Value {
    json!({"resourceId":"red","assetId":"upload","kind":"image","name":"角色.png","bytes":0,
        "mimeType":"","purpose":"character"})
}
fn image_node() -> Value {
    json!({"resourceId":"green","nodeId":"node","kind":"image","name":"片尾","bytes":0,
        "mimeType":"","purpose":"last-frame"})
}

async fn upstream() -> (String, mpsc::Receiver<Value>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel(8);
    let router=Router::new().route("/v1/chat/completions",post(move |Json(body):Json<Value>|async move{
        tx.send(body).await.unwrap();
        ([("content-type","text/event-stream")],
            "data: {\"choices\":[{\"delta\":{\"content\":\"已\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"读取\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
    })).layer(DefaultBodyLimit::max(50<<20));
    let request = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, rx, request)
}

async fn send(base: &str, prepared: &Prepared, rx: &mut mpsc::Receiver<Value>) -> Vec<Value> {
    let messages = [
        ("system", "你是创作助手"),
        ("user", "上一轮"),
        ("assistant", "好的"),
        ("user", "分析素材"),
    ]
    .into_iter()
    .map(|(role, text)| ChatMessage {
        role: role.into(),
        content: text.into(),
    })
    .collect();
    let req = TextGenerationRequest {
        base_url: base.to_owned(),
        api_key: String::new(),
        model: "vision-test".into(),
        messages,
        temperature: Some(0.7),
    };
    let mut deltas = vec![];
    let answer = stream(
        &SafeHttpClient::from_env().unwrap(),
        &req,
        prepared,
        |delta| {
            deltas.push(delta);
            async { Ok(()) }
        },
    )
    .await
    .unwrap();
    assert_eq!(answer, "已读取");
    assert_eq!(deltas, ["已", "读取"]);
    let body = rx.recv().await.unwrap();
    assert_eq!(body["model"], "vision-test");
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][1]["content"], "上一轮");
    assert_eq!(body["messages"][2]["content"], "好的");
    assert_eq!(body["messages"][3]["content"][0]["text"], "分析素材");
    assert!(!body.to_string().contains("do-not-include"));
    assert!(!body.to_string().contains("never-send"));
    body["messages"][3]["content"].as_array().unwrap().clone()
}

fn raw(parts: &[Value], field: &str) -> Vec<Vec<u8>> {
    parts
        .iter()
        .filter(|v| v["type"] == field)
        .map(|v| {
            let encoded = if field == "input_audio" {
                v[field]["data"].as_str().unwrap()
            } else {
                v[field]["url"]
                    .as_str()
                    .unwrap()
                    .split_once(";base64,")
                    .unwrap()
                    .1
            };
            STANDARD.decode(encoded).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn model_receives_owned_bytes_and_history_holds_only_descriptors() {
    let f = Fixture::new().await;
    f.images().await;
    let (base, mut rx, server) = upstream().await;
    let references = [
        json!({"kind":"asset","id":"text"}),
        json!({"kind":"canvas","id":"story"}),
        json!({"kind":"asset","id":"text"}),
    ];
    let mut first = prepare(&f.ops, "current", &[image_asset()], &references)
        .await
        .unwrap();
    let second = prepare(&f.ops, "current", &[image_node()], &[])
        .await
        .unwrap();
    let a = send(&base, &first, &mut rx).await;
    let b = send(&base, &second, &mut rx).await;
    assert_eq!(raw(&a, "image_url"), [png(50)]);
    assert_eq!(raw(&b, "image_url"), [png(180)]);
    let labels = serde_json::to_string(&a).unwrap();
    assert!(labels.contains("参考台词，雨停了。"));
    assert!(labels.contains("桥边的老人"));
    assert!(labels.contains("@[asset:text]"));
    assert!(labels.contains("character"));
    let view = json!({"attachments":first.attachments,"references":first.references});
    assert_eq!(view["attachments"][0]["bytes"], png(50).len());
    assert_eq!(view["attachments"][0]["mimeType"], "image/png");
    assert_eq!(view["references"].as_array().unwrap().len(), 3);
    assert!(!view.to_string().contains("base64"));
    let history = prepare(
        &f.ops,
        "current",
        view["attachments"].as_array().unwrap(),
        view["references"].as_array().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(send(&base, &history, &mut rx).await, a);
    let reference_only = prepare(
        &f.ops,
        "current",
        &[],
        &[json!({"kind":"asset","id":"upload"})],
    )
    .await
    .unwrap();
    assert!(reference_only.attachments.is_empty());
    assert_eq!(
        raw(&send(&base, &reference_only, &mut rx).await, "image_url"),
        [png(50)]
    );
    first.extend(second).unwrap();
    let combined = send(&base, &first, &mut rx).await;
    assert_eq!(raw(&combined, "image_url"), [png(50), png(180)]);
    let mut followup = [
        json!({"role":"user","content":"之前"}),
        json!({"role":"user","content":""}),
        json!({"role":"assistant","content":"工具"}),
        json!({"role":"tool","content":"结果"}),
    ];
    let original = followup.clone();
    first.apply(&mut followup).unwrap();
    assert_eq!(followup[0], original[0]);
    assert_eq!(followup[2..], original[2..]);
    assert_eq!(
        raw(followup[1]["content"].as_array().unwrap(), "image_url"),
        [png(50), png(180)]
    );
    let reply=beeftv_providers::client::stream_assistant(
        &SafeHttpClient::from_env().unwrap(),&base,"","local",&followup[..2],
        &[json!({"type":"function","function":{"name":"get_canvas_summary","parameters":{"type":"object"}}})],
        |_|async{Ok(())}).await.unwrap();
    assert_eq!(reply.content, "已读取");
    let submitted = rx.recv().await.unwrap();
    assert_eq!(submitted["messages"][1], followup[1]);
    assert_eq!(
        submitted["tools"][0]["function"]["name"],
        "get_canvas_summary"
    );
    server.abort();
    f.close().await;
}

#[tokio::test]
async fn rejects_foreign_stale_ambiguous_and_unsafe_inputs() {
    let f = Fixture::new().await;
    f.images().await;
    f.resource("other", "foreign", "image", "image/png", &png(77))
        .await;
    f.asset(
        "other",
        "offscope",
        "image",
        json!({"storageKey":"resource:foreign"}),
    )
    .await;
    f.asset(
        OWNER,
        "private",
        "text",
        json!({"content":"http://[::1]/secret"}),
    )
    .await;
    f.canvas("other", "notours", json!([])).await;
    assert!(
        prepare(&f.ops, "notours", &[image_asset()], &[])
            .await
            .is_err()
    );
    for (k, v) in [
        ("resourceId", json!("green")),
        ("resourceId", json!("foreign")),
        ("assetId", json!("offscope")),
        ("assetId", json!("")),
        ("nodeId", json!("node")),
        ("start", json!(1)),
        ("kind", json!("audio")),
        ("purpose", json!("invalid")),
        ("url", json!("file:///etc/passwd")),
        ("name", json!("http://localhost/file")),
        ("resourceId", json!("../red")),
        ("bytes", json!(-5)),
    ] {
        let mut invalid = image_asset();
        invalid[k] = v;
        assert!(
            prepare(&f.ops, "current", &[image_node(), invalid], &[])
                .await
                .is_err(),
            "{k}"
        );
    }
    for reference in [
        json!({"kind":"canvas","id":"notours"}),
        json!({"kind":"asset","id":"offscope"}),
        json!({"kind":"asset","id":"private"}),
        json!({"kind":"asset","url":"file:///tmp"}),
        json!({"kind":"asset","id":"text","extra":"ignored?"}),
        json!({"kind":"path","id":"file"}),
    ] {
        assert!(
            prepare(
                &f.ops,
                "current",
                &[image_node()],
                std::slice::from_ref(&reference)
            )
            .await
            .is_err(),
            "{reference}"
        );
    }
    assert!(
        prepare(&f.ops, "current", &vec![image_asset(); 17], &[])
            .await
            .is_err()
    );
    for value in [
        "data:image/png;base64,ZmFrZQ==",
        "http://127.0.0.1:72/private",
        "https://[::ffff:127.0.0.1]/local",
        "http://2130706433/example",
        "https://private.lan/source",
        "file:///C:/Users/local/frame.png",
        "检查本机 C:\\temp\\secret",
        "Authorization: Bearer dummy",
        "{\"apiKey\":\"fixture\"}",
        "https://example.org/media?X-Amz-Signature=fixture",
        "http://192.168.1.3/private",
    ] {
        assert!(validate_message(value).is_err(), "{value}");
    }
    validate_message("按 https://example.org/story 描述创作，引用 @图像").unwrap();
    f.close().await;
}

#[tokio::test]
async fn large_image_preview_preserves_the_original_and_detects_later_replacement() {
    use image::{
        ExtendedColorType, ImageEncoder,
        codecs::png::{CompressionType, FilterType, PngEncoder},
    };
    let f = Fixture::new().await;
    let mut bytes = vec![];
    PngEncoder::new_with_quality(
        &mut bytes,
        CompressionType::Uncompressed,
        FilterType::NoFilter,
    )
    .write_image(
        &vec![102; 1800 * 640 * 3],
        1800,
        640,
        ExtendedColorType::Rgb8,
    )
    .unwrap();
    assert!(bytes.len() > 3 << 20);
    f.resource(OWNER, "red", "image", "image/png", &bytes).await;
    f.asset(
        OWNER,
        "upload",
        "image",
        json!({"storageKey":"resource:red"}),
    )
    .await;
    f.canvas(OWNER, "current", json!([])).await;
    let first = prepare(&f.ops, "current", &[image_asset()], &[])
        .await
        .unwrap();
    let mut messages = [json!({"role":"user","content":"描述图像"})];
    first.apply(&mut messages).unwrap();
    let parts = messages[0]["content"].as_array().unwrap();
    assert!(
        parts
            .iter()
            .any(|p| p["text"].as_str().is_some_and(|v| v.contains("预览")))
    );
    let received = raw(parts, "image_url");
    assert_eq!(
        image::guess_format(&received[0]).unwrap(),
        image::ImageFormat::Jpeg
    );
    assert_eq!(image::load_from_memory(&received[0]).unwrap().width(), 1600);
    assert_eq!(first.attachments[0]["bytes"], bytes.len());
    let store = LocalResourceStore::from_data_dir(f.db.data_dir());
    let file = store.resolve_path("creator/red.png").unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    bytes[30] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    assert!(
        prepare(&f.ops, "current", &first.attachments, &first.references)
            .await
            .is_err()
    );
    f.close().await;
}

#[tokio::test]
async fn scoped_go_files_are_readable_and_forged_storage_keys_are_rejected() {
    let f = Fixture::new().await;
    f.canvas(OWNER, "current", json!([])).await;
    let store = LocalResourceStore::from_data_dir(f.db.data_dir());
    let image = png(88);
    let file = |owner: &str| format!("users/{owner}/image/2026/09/01/legacy.png");
    for (key, owner) in [("legacy", OWNER), ("borrowed", "another")] {
        let path = store.resolve_path(&file(owner)).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &image).unwrap();
        repo::create_resource(
            f.db.pool(),
            OWNER,
            repo::CreateResourceInput {
                id: Some(key.into()),
                kind: "image".into(),
                provider: "local".into(),
                object_key: file(owner),
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: image.len() as i64,
                width: 9,
                height: 6,
                duration_ms: 0,
                etag: String::new(),
            },
        )
        .await
        .unwrap();
        f.asset(
            OWNER,
            key,
            "image",
            json!({"dataUrl":format!("/api/resources/{key}/file?account=user")}),
        )
        .await;
    }
    let item = |id: &str| json!({"resourceId":id,"assetId":id,"kind":"image","purpose":"analysis","name":"画面"});
    assert!(
        prepare(&f.ops, "current", &[item("borrowed")], &[])
            .await
            .is_err()
    );
    let ready = prepare(&f.ops, "current", &[item("legacy")], &[])
        .await
        .unwrap();
    let mut messages = [json!({"role":"user","content":"查看画面"})];
    ready.apply(&mut messages).unwrap();
    assert_eq!(
        raw(messages[0]["content"].as_array().unwrap(), "image_url"),
        [image]
    );
    f.close().await;
}

#[tokio::test]
async fn gif_is_limited_to_its_first_frame() {
    if ffmpeg::resolve_ffmpeg().is_err() {
        eprintln!("需要 FFmpeg，未执行 GIF 首帧检查");
        return;
    }
    let f = Fixture::new().await;
    let bytes = STANDARD
        .decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==")
        .unwrap();
    f.resource(OWNER, "red", "image", "image/gif", &bytes).await;
    f.asset(
        OWNER,
        "upload",
        "image",
        json!({"storageKey":"resource:red"}),
    )
    .await;
    f.canvas(OWNER, "current", json!([])).await;
    let ready = prepare(&f.ops, "current", &[image_asset()], &[])
        .await
        .unwrap();
    let mut messages = [json!({"role":"user","content":"查看动图"})];
    ready.apply(&mut messages).unwrap();
    let parts = messages[0]["content"].as_array().unwrap();
    assert!(
        parts
            .iter()
            .any(|p| p["text"].as_str().is_some_and(|v| v.contains("首帧")))
    );
    let frames = raw(parts, "image_url");
    assert_eq!(frames.len(), 1);
    assert_eq!(image::load_from_memory(&frames[0]).unwrap().width(), 1);
    assert_eq!(ready.attachments[0]["mimeType"], "image/gif");
    f.close().await;
}

#[tokio::test]
async fn interval_audio_and_video_are_real_bounded_inputs() {
    if ffmpeg::resolve_ffmpeg().is_err() || ffmpeg::resolve_ffprobe().is_err() {
        eprintln!("需要 FFmpeg 和 FFprobe，未执行音视频片段检查");
        return;
    }
    let f = Fixture::new().await;
    let dir = f.db.data_dir();
    for (id, args, mime) in [
        (
            "audio",
            vec![
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=mono:d=2",
                "-c:a",
                "pcm_s16le",
                "-f",
                "wav",
            ],
            "audio/wav",
        ),
        (
            "video",
            vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=120x72:d=2:r=12",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-threads",
                "1",
                "-f",
                "mp4",
            ],
            "video/mp4",
        ),
    ] {
        let file = dir.join(format!("{id}.test"));
        let mut cmd = tokio::process::Command::new(ffmpeg::resolve_ffmpeg().unwrap());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        assert!(
            cmd.args(["-nostdin", "-v", "error"])
                .args(args)
                .arg(&file)
                .status()
                .await
                .unwrap()
                .success()
        );
        let bytes = std::fs::read(file).unwrap();
        f.resource(OWNER, id, id, mime, &bytes).await;
        f.asset(
            OWNER,
            id,
            id,
            json!({"storageKey":format!("resource:{id}")}),
        )
        .await;
    }
    f.canvas(OWNER, "current", json!([])).await;
    let item = |id: &str, end: f64| {
        json!({"resourceId":id,"assetId":id,"kind":id,"purpose":"analysis",
        "mimeType":"","name":id,"bytes":0,"start":0.5,"end":end,"durationMs":9999})
    };
    assert!(
        prepare(&f.ops, "current", &[item("video", 3.)], &[])
            .await
            .is_err()
    );
    assert!(
        prepare(&f.ops, "current", &[item("audio", 0.5)], &[])
            .await
            .is_err()
    );
    let ready = prepare(
        &f.ops,
        "current",
        &[item("video", 1.5), item("audio", 1.)],
        &[],
    )
    .await
    .unwrap();
    assert_eq!(ready.attachments[0]["durationMs"], 2000);
    let (base, mut rx, server) = upstream().await;
    let parts = send(&base, &ready, &mut rx).await;
    let audio = raw(&parts, "input_audio");
    assert_eq!(audio.len(), 1);
    assert_eq!(audio[0].len(), 44 + 24000);
    assert_eq!(&audio[0][..4], b"RIFF");
    let video = raw(&parts, "video_url");
    assert_eq!(video.len(), 1);
    let file = dir.join("received.mp4");
    std::fs::write(&file, &video[0]).unwrap();
    let info = probe::probe_video(&file).await.unwrap();
    assert!(
        info.has_video && (900..=1100).contains(&info.duration_ms),
        "{info:?}"
    );
    assert!(std::fs::read_dir(dir).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".assistant-media-")
    }));
    server.abort();
    f.close().await;
}
