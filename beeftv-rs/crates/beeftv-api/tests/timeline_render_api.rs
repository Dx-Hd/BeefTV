use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo, repo_timeline};
use beeftv_media::{ffmpeg::resolve_ffmpeg, probe::probe_video, storage::LocalResourceStore};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

const OWNER: &str = "timeline-owner";

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    db: Database,
    root: Temp,
    project: String,
    store: LocalResourceStore,
    worker: TaskWorkerHandle,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let root =
            Temp(std::env::temp_dir().join(format!("beeftv-timeline-test-{}", Uuid::new_v4())));
        fs::create_dir(&root.0).unwrap();
        let db = Database::open(&DbConfig::from_data_dir(&root.0))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        let project = repo::create_project(
            db.pool(),
            OWNER,
            repo::CreateProjectInput {
                name: "成片校验".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
        let store = LocalResourceStore::from_data_dir(&root.0);
        let plugin_registry = PluginRegistry::with_builtins();
        let text_replay = TextReplayHub::new();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            store.clone(),
            plugin_registry.clone(),
            1,
        );
        let agent = AgentRuntime::new(WorkspaceOps::new(
            db.clone(),
            OWNER.into(),
            Some(worker.clone()),
        ));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: OWNER.into(),
            text_replay,
            storage: store.clone(),
            plugin_registry,
            worker: worker.clone(),
            agent,
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });
        Self {
            db,
            root,
            project,
            store,
            worker,
            app,
        }
    }
    async fn close(self) {
        self.worker.shutdown();
        self.db.pool().close().await;
    }
    async fn register(&self, owner: &str, id: &str, file: &str, mime: &str, bytes: &[u8]) {
        let stored = self
            .store
            .put_bytes(owner, id, Some(file), Some(mime), bytes)
            .await
            .unwrap();
        repo::create_resource(
            self.db.pool(),
            owner,
            repo::CreateResourceInput {
                id: Some(id.into()),
                kind: stored.kind,
                provider: "local".into(),
                object_key: stored.object_key,
                public_url: String::new(),
                mime_type: stored.mime_type,
                size: stored.size,
                etag: stored.etag,
                width: 0,
                height: 0,
                duration_ms: 0,
            },
        )
        .await
        .unwrap();
    }
    async fn request(&self, path: &str, data: Option<&Value>, status: u16) -> Value {
        let body = data.map(|v| Body::from(v.to_string())).unwrap_or_default();
        let req = Request::builder()
            .uri(format!("/api{path}"))
            .method(if data.is_some() { "POST" } else { "GET" })
            .header("Content-Type", "application/json")
            .body(body)
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let actual = res.status();
        let body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 2 << 20).await.unwrap()).unwrap();
        assert_eq!(actual.as_u16(), status, "{path}: {body}");
        assert_eq!(body["code"] == 0, status == 200, "{body}");
        body["data"].clone()
    }
    async fn render(&self, data: &Value, status: u16) -> Value {
        self.request("/timeline/renders", Some(data), status).await
    }
    async fn done(&self, id: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(50), async {
            loop {
                let row = self.request(&format!("/tasks/{id}"), None, 200).await;
                if !matches!(row["status"].as_str(), Some("queued" | "running")) {
                    return row;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        })
        .await
        .expect("时间线渲染任务超时")
    }
    async fn file(&self, id: &str) -> PathBuf {
        let row = repo::get_resource(self.db.pool(), OWNER, id)
            .await
            .unwrap()
            .unwrap();
        self.store.resolve_path(&row.object_key).unwrap()
    }
}

#[tokio::test]
async fn read_only_plan_accepts_node_sources_but_render_requires_owned_resources() {
    let f = Fixture::new().await;
    let mut body = json!({"projectId":f.project,"clientOperationId":"workbench-timeline-1",
        "timeline":{"version":2,"durationMs":3600,"tracks":[{"id":"v"},{"id":"s"},{"id":"a","muted":true}],
            "clips":[
                {"id":"video","nodeId":"node-1","trackId":"v","kind":"video","durationMs":1000,"startMs":500},
                {"id":"sound","nodeId":"node-2","trackId":"a","kind":"audio","durationMs":1000,"startMs":350},
                {"id":"title","trackId":"s","kind":"subtitle","text":"镜头一","startMs":700,"durationMs":500}
            ]},"sources":[{"id":"node-1","kind":"video","hasVideo":true,"hasAudio":false},{"id":"node-2","kind":"audio","hasAudio":true}]});
    let plan = f.request("/timeline/render-plan", Some(&body), 200).await;
    assert_eq!(plan["version"], 1);
    assert_eq!(plan["segments"][0]["kind"], "gap");
    assert_eq!(plan["segments"][1]["sourceId"], "node-1");
    assert_eq!(plan["segments"][1]["hasAudio"], false);
    assert_eq!(plan["segments"][2]["durationMs"], 2100);
    assert_eq!(plan["audio"][0]["muted"], true);
    assert_eq!(
        plan["subtitleSrt"],
        "1\n00:00:00,700 --> 00:00:01,200\n镜头一\n\n"
    );
    f.render(&body, 400).await;
    body.as_object_mut().unwrap().remove("sources");
    body["timeline"]["clips"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    body["timeline"]["clips"][0]["directMedia"] =
        json!({"storageKey":"resource:../private.wav","url":"file:///blocked"});
    f.render(&body, 400).await;
    f.register(
        "elsewhere",
        "another",
        "movie.mp4",
        "video/mp4",
        b"not-a-video",
    )
    .await;
    body["timeline"]["clips"][0]["directMedia"] = json!({"storageKey":"resource:another"});
    f.render(&body, 404).await;
    assert!(
        repo::task_by_operation(f.db.pool(), OWNER, "workbench-timeline-1")
            .await
            .unwrap()
            .is_none()
    );
    f.close().await;
}

#[tokio::test]
#[ignore = "requires full FFmpeg and FFprobe"]
async fn audio_only_project_has_timed_silence_black_frames_and_optional_subtitles() {
    let f = Fixture::new().await;
    ffmpeg(
        &f.root.0,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=700:sample_rate=44100:duration=0.6",
            "-c:a",
            "pcm_s16le",
            "solo.wav",
        ],
    );
    f.register(
        OWNER,
        "solo",
        "solo.wav",
        "audio/wav",
        &fs::read(f.root.0.join("solo.wav")).unwrap(),
    )
    .await;
    let body = json!({"projectId":f.project,"clientOperationId":"only-voice-0002",
        "timeline":{"version":2,"durationMs":1300,"output":{"width":320,"height":180,"fps":20,"burnSubtitles":false},
        "clips":[{"id":"speech","kind":"audio","startMs":500,"durationMs":500,"directMedia":{"storageKey":"resource:solo"}},
            {"id":"caption","kind":"subtitle","startMs":400,"durationMs":600,"text":"禁用字幕"}]}});
    let task = f.render(&body, 200).await;
    let done = f.done(task["id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let result: Value = serde_json::from_str(done["resultJson"].as_str().unwrap()).unwrap();
    assert!(result.get("subtitleSrt").is_none());
    let output = f.file(result["resourceId"].as_str().unwrap()).await;
    assert!(frame(&output, "0.75").iter().all(|v| *v < 15));
    let pcm = ffmpeg(
        output.parent().unwrap(),
        &[
            "-i",
            output.file_name().unwrap().to_str().unwrap(),
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            "8000",
            "-f",
            "s16le",
            "pipe:1",
        ],
    );
    assert!(volume(&pcm, 100, 300) < 30);
    assert!(volume(&pcm, 600, 250) > 500);
    assert!(volume(&pcm, 1080, 100) < 30);
    f.close().await;
}

fn ffmpeg(dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut cmd = std::process::Command::new(resolve_ffmpeg().unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .current_dir(dir)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "1",
            "-filter_threads",
            "1",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

async fn clips(f: &Fixture) {
    let path = &f.root.0;
    ffmpeg(
        path,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=green:s=160x90:r=20:d=0.3[a];color=red:s=160x90:r=20:d=1.2[b];[a][b]concat=n=2:v=1:a=0",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=500:sample_rate=44100:duration=1.5",
            "-t",
            "1.5",
            "-r",
            "20",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "1",
            "-c:a",
            "aac",
            "intro.mp4",
        ],
    );
    ffmpeg(
        path,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=900:sample_rate=44100:duration=1",
            "-c:a",
            "pcm_s16le",
            "narration.wav",
        ],
    );
    image::RgbImage::from_pixel(160, 90, image::Rgb([8, 26, 205]))
        .save(path.join("blue.png"))
        .unwrap();
    for (id, file, mime) in [
        ("video", "intro.mp4", "video/mp4"),
        ("still", "blue.png", "image/png"),
        ("voice", "narration.wav", "audio/wav"),
    ] {
        f.register(OWNER, id, file, mime, &fs::read(path.join(file)).unwrap())
            .await;
    }
}

fn scene(project: &str) -> Value {
    json!({"projectId":project,"clientOperationId":"sync-export-0001","timeline":{
        "version":2,"durationMs":2100,"output":{"width":320,"height":180,"fps":20,"sampleRate":44100,"burnSubtitles":true},
        "tracks":[{"id":"v"},{"id":"voice"},{"id":"muted","muted":true},{"id":"sub"}],
        "clips":[
            {"id":"caption","trackId":"sub","kind":"subtitle","startMs":1100,"durationMs":350,"text":"字幕 SYNC"},
            {"id":"still","trackId":"v","kind":"image","startMs":900,"durationMs":900,"directMedia":{"storageKey":"resource:still"}},
            {"id":"spoken","trackId":"voice","kind":"audio","startMs":1000,"durationMs":600,"sourceStartMs":200,"fadeInMs":100,"fadeOutMs":100,"directMedia":{"storageKey":"resource:voice"}},
            {"id":"bed","trackId":"muted","kind":"audio","startMs":600,"durationMs":1100,"directMedia":{"storageKey":"resource:video"}},
            {"id":"intro","trackId":"v","kind":"video","startMs":0,"durationMs":600,"sourceStartMs":400,"directMedia":{"storageKey":"resource:video","url":"https://invalid.example/?token=untrusted-url"}}
        ]
    }})
}

fn frame(path: &Path, at: &str) -> Vec<u8> {
    let answer = ffmpeg(
        path.parent().unwrap(),
        &[
            "-ss",
            at,
            "-i",
            path.file_name().unwrap().to_str().unwrap(),
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ],
    );
    assert_eq!(answer.len(), 320 * 180 * 3);
    answer
}

fn volume(bytes: &[u8], start_ms: usize, duration_ms: usize) -> u64 {
    let start = start_ms * 16;
    let count = duration_ms * 16;
    bytes[start..start + count]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u64::from(i16::from_le_bytes(*p).unsigned_abs()))
        .sum::<u64>()
        / (count as u64 / 2)
}

#[tokio::test]
#[ignore = "requires full FFmpeg, FFprobe, libass and fonts"]
async fn native_movie_honours_offsets_silence_fades_aspect_and_subtitle_timing() {
    let f = Fixture::new().await;
    clips(&f).await;
    let mut data = scene(&f.project);
    let (first, replay) = tokio::join!(f.render(&data, 200), f.render(&data, 200));
    let id = first["id"].as_str().unwrap();
    assert_eq!(replay["id"], id);
    let done = f.done(id).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["progress"], 100);
    assert!(!done.to_string().contains("untrusted-url"));
    let result: Value = serde_json::from_str(done["resultJson"].as_str().unwrap()).unwrap();
    let resource = result["resourceId"].as_str().unwrap();
    assert_eq!(result["video"]["resourceId"], resource);
    assert_eq!(result["fileName"], "timeline-render.mp4");
    assert_eq!(
        result["subtitleSrt"],
        "1\n00:00:01,100 --> 00:00:01,450\n字幕 SYNC\n\n"
    );
    let path = f.file(resource).await;
    let facts = probe_video(&path).await.unwrap();
    assert_eq!((facts.width, facts.height), (320, 180));
    assert_eq!(facts.video_codec, "h264");
    assert!(facts.has_audio && (facts.duration_ms - 2100).abs() <= 100);
    assert_eq!(result["size"], fs::metadata(&path).unwrap().len());
    assert_eq!(result["durationMs"], facts.duration_ms);
    assert_eq!(
        repo::resource_by_upload_key(f.db.pool(), OWNER, &repo_timeline::artifact_key(id))
            .await
            .unwrap()
            .unwrap()
            .id,
        resource
    );
    let red = frame(&path, "0.1");
    assert!(red[0] > 195 && red[1] < 35);
    let gap = frame(&path, "0.75");
    assert!(gap.iter().all(|value| *value < 15));
    let caption = frame(&path, "1.25");
    let blue = frame(&path, "1.65");
    assert!(blue[2] > 185 && blue[0] < 35);
    let white = |bytes: &[u8]| {
        bytes
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|pixel| pixel.iter().all(|c| *c > 165))
            .count()
    };
    assert!(
        white(&caption) > 5 && white(&blue) == 0,
        "字幕应仅在指定时间段出现"
    );
    let pcm = ffmpeg(
        path.parent().unwrap(),
        &[
            "-i",
            path.file_name().unwrap().to_str().unwrap(),
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            "8000",
            "-f",
            "s16le",
            "pipe:1",
        ],
    );
    assert!(volume(&pcm, 100, 300) > 500);
    assert!(volume(&pcm, 700, 180) < 30);
    let voice = volume(&pcm, 1200, 200);
    assert!(
        voice > 500 && volume(&pcm, 1000, 30) < voice / 2 && volume(&pcm, 1570, 30) < voice / 2
    );
    assert!(volume(&pcm, 1700, 100) < 30);
    assert_eq!(f.render(&data, 200).await["id"], id);
    data["timeline"]["clips"][4]["sourceStartMs"] = json!(1400);
    f.render(&data, 409).await;
    data["clientOperationId"] = json!("overflow-export-002");
    let invalid = f.render(&data, 200).await;
    let failed = f.done(invalid["id"].as_str().unwrap()).await;
    assert_eq!(failed["status"], "failed");
    assert!(failed["error"].as_str().unwrap().contains("时长不足"));
    assert_eq!(
        repo::list_resources(f.db.pool(), OWNER, None, 20)
            .await
            .unwrap()
            .len(),
        4
    );
    assert!(
        !fs::read_dir(&f.root.0)
            .unwrap()
            .flatten()
            .any(|item| item.file_name().to_string_lossy().starts_with(".timeline-"))
    );
    f.close().await;
}

#[tokio::test]
async fn personal_transcription_rejects_foreign_or_non_audio_sources_before_contacting_a_service() {
    let f = Fixture::new().await;
    f.register(
        "different-user",
        "speech-in-other-workspace",
        "track.wav",
        "audio/wav",
        b"private",
    )
    .await;
    f.register(OWNER, "still-image", "still.png", "image/png", b"image")
        .await;
    f.register(OWNER, "sound-file", "track.wav", "audio/wav", b"audio")
        .await;
    for (resource_id, model) in [
        ("speech-in-other-workspace", ""),
        ("speech-in-other-workspace", "hosted"),
        ("still-image", ""),
        ("still-image", "hosted"),
    ] {
        let params = json!({"resourceId":resource_id,"model":model,
            "clientOperationId":"private-asr-1","language":"zh"});
        f.request("/timeline/transcriptions", Some(&params), 400)
            .await;
    }
    let params = json!({"language":"zh","resourceId":"sound-file","model":"unpaired",
        "clientOperationId":"private-asr-1","serviceUrl":"http://invalid.invalid"});
    f.request("/timeline/transcriptions", Some(&params), 409)
        .await;
    assert!(
        repo::task_by_operation(f.db.pool(), OWNER, "private-asr-1")
            .await
            .unwrap()
            .is_none()
    );
    f.close().await;
}
