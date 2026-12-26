//! 个人与团队字幕转写。上传前再次核对操作者、节点、素材指纹和服务连接，绝不按请求体中的地址发出音频。
use super::{Database, LocalResourceStore, SafeHttpClient, TaskRow, TaskRunError};
use beeftv_core::{connection, password::sha256_hex};
use beeftv_db::{models::ResourceRow, repo};
use beeftv_media::{ffmpeg::resolve_ffmpeg, r2};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::watch,
};
use uuid::Uuid;

const SOURCE_LIMIT: u64 = 256 << 20;
const PCM_LIMIT: usize = 24 << 20;
const CHANGED: &str = "团队画布、成员权限或素材已变化，请重新确认";
const DECODE: &str = "无法提取可用音轨，请确认文件格式和音频内容";
type Check<T> = Result<T, &'static str>;

pub fn local_config() -> Check<String> {
    let base = std::env::var("CANVAS_WHISPER_BASE_URL").unwrap_or_default();
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("未配置本地转写服务，请设置 CANVAS_WHISPER_BASE_URL");
    }
    let url = reqwest::Url::parse(base).map_err(|_| "本地转写服务配置无效")?;
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()))
    {
        return Err("本地转写只支持本机 whisper.cpp 服务地址");
    }
    Ok(base.to_string())
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub async fn target(db: &Database, speech: &Value) -> Check<(ResourceRow, String)> {
    if let Some(user) = speech["workspaceId"].as_str() {
        if speech.get("teamId").is_some() || user.is_empty() {
            return Err(CHANGED);
        }
        let row = repo::get_resource(db.pool(), user, string(&speech["resourceId"]))
            .await
            .map_err(|_| "转写素材暂时不可用")?
            .ok_or("转写素材不存在或不属于当前工作区")?;
        if row.status != "ready"
            || !matches!(row.kind.as_str(), "audio" | "video")
            || row.size <= 0
            || row.size as u64 > SOURCE_LIMIT
            || !matches!(row.provider.as_str(), "local" | "s3")
        {
            return Err("请选择已就绪的音视频素材");
        }
        demuxer(&row.mime_type)?;
        let fingerprint = sha256_hex(
            &json!([
                row.user_id,
                row.id,
                row.object_key,
                row.provider,
                row.endpoint,
                row.bucket,
                row.size,
                row.mime_type,
                row.etag
            ])
            .to_string(),
        );
        return Ok((row, fingerprint));
    }
    let team = string(&speech["teamId"]);
    let canvas = string(&speech["canvasId"]);
    let resource = string(&speech["resourceId"]);
    let member = string(&speech["memberId"]);
    if !repo::list_team_members(db.pool(), team)
        .await
        .map_err(|_| CHANGED)?
        .iter()
        .any(|m| {
            m.id == member
                && m.active
                && matches!(m.role.as_str(), "owner" | "admin" | "editor" | "member")
        })
    {
        return Err(CHANGED);
    }
    let doc = repo::get_canvas_project(db.pool(), team, canvas)
        .await
        .map_err(|_| CHANGED)?
        .ok_or(CHANGED)?;
    if doc.revision < 1 || doc.revision != speech["canvasRevision"].as_i64().ok_or(CHANGED)? {
        return Err(CHANGED);
    }
    let document = serde_json::from_str::<Value>(&doc.payload_json).map_err(|_| CHANGED)?;
    let mut nodes = document["nodes"]
        .as_array()
        .ok_or(CHANGED)?
        .iter()
        .filter(|n| n["id"] == speech["nodeId"]);
    let node = nodes.next().ok_or(CHANGED)?;
    let kind = string(&node["type"]);
    let key = format!("resource:{resource}");
    if nodes.next().is_some()
        || !matches!(kind, "audio" | "video")
        || node["metadata"]["storageKey"] != key
    {
        return Err(CHANGED);
    }
    let asset_id = string(&node["metadata"]["assetId"]);
    let asset = repo::get_asset(db.pool(), team, asset_id)
        .await
        .map_err(|_| CHANGED)?
        .ok_or(CHANGED)?;
    let payload = serde_json::from_str::<Value>(&asset.payload_json).map_err(|_| CHANGED)?;
    if asset.kind != kind || asset.status == "archived" || payload["data"]["storageKey"] != key {
        return Err(CHANGED);
    }
    let row = repo::get_resource(db.pool(), team, resource)
        .await
        .map_err(|_| CHANGED)?
        .ok_or(CHANGED)?;
    if row.status != "ready"
        || row.kind != kind
        || !row.mime_type.starts_with(&format!("{kind}/"))
        || row.size <= 0
        || row.size as u64 > SOURCE_LIMIT
    {
        return Err(CHANGED);
    }
    let fingerprint = sha256_hex(
        &json!([
            asset_id,
            resource,
            row.object_key,
            row.provider,
            row.endpoint,
            row.bucket,
            row.size,
            row.mime_type,
            row.etag,
            row.updated_at
        ])
        .to_string(),
    );
    Ok((row, fingerprint))
}

pub(super) fn demuxer(mime: &str) -> Check<&'static str> {
    Ok(match mime.split(';').next().unwrap_or_default().trim() {
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/mpeg" | "audio/mp3" | "audio/x-mpeg" => "mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" | "video/mp4" | "video/quicktime"
        | "video/3gpp" | "audio/3gpp" => "mov",
        "audio/webm" | "video/webm" | "video/x-matroska" => "matroska",
        "audio/ogg" | "audio/opus" | "video/ogg" => "ogg",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        "video/x-msvideo" => "avi",
        "video/mpeg" => "mpeg",
        "video/mp2t" => "mpegts",
        _ => return Err("当前素材格式不支持转写"),
    })
}

pub(super) async fn feed(
    db: &Database,
    store: &LocalResourceStore,
    row: &ResourceRow,
    mut input: impl tokio::io::AsyncWrite + Unpin,
) -> Check<String> {
    let mut digest = Sha256::new();
    let mut total = 0;
    match row.provider.as_str() {
        "local" => {
            let (mut file, length) = store
                .open_file(&row.object_key)
                .await
                .map_err(|_| CHANGED)?;
            if length != row.size as u64 {
                return Err(CHANGED);
            }
            let mut buffer = vec![0; 65536];
            loop {
                let n = file.read(&mut buffer).await.map_err(|_| CHANGED)?;
                if n == 0 {
                    break;
                }
                total += n;
                if total > row.size as usize {
                    return Err(CHANGED);
                }
                digest.update(&buffer[..n]);
                input.write_all(&buffer[..n]).await.map_err(|_| DECODE)?;
            }
        }
        "s3" => {
            let cfg = r2::load_config(db.data_dir()).map_err(|_| CHANGED)?;
            if !cfg.enabled
                || cfg.bucket != row.bucket
                || cfg.endpoint.trim_end_matches('/') != row.endpoint.trim_end_matches('/')
            {
                return Err(CHANGED);
            }
            let url = r2::resolve_read_url(&cfg, &row.object_key).map_err(|_| CHANGED)?;
            let mut res = SafeHttpClient::from_env()
                .and_then(|c| c.for_origin(&url))
                .map_err(|_| CHANGED)?
                .send_json(Method::GET, &url, HeaderMap::new(), None)
                .await
                .map_err(|_| CHANGED)?;
            if !res.status().is_success() {
                return Err(CHANGED);
            }
            while let Some(bytes) = res.chunk().await.map_err(|_| CHANGED)? {
                total += bytes.len();
                if total > row.size as usize {
                    return Err(CHANGED);
                }
                digest.update(&bytes);
                input.write_all(&bytes).await.map_err(|_| DECODE)?;
            }
        }
        _ => return Err(CHANGED),
    }
    if total != row.size as usize {
        return Err(CHANGED);
    }
    Ok(format!("{:x}", digest.finalize()))
}

async fn decode(
    db: &Database,
    store: &LocalResourceStore,
    speech: &Value,
) -> Check<(Value, Vec<u8>)> {
    let (row, fingerprint) = target(db, speech).await?;
    let format = demuxer(&row.mime_type)?;
    let mut cmd =
        Command::new(resolve_ffmpeg().map_err(|_| "音频预处理依赖未安装（需要 FFmpeg）")?);
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-xerror",
        "-err_detect",
        "explode",
        "-max_alloc",
        "67108864",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-protocol_whitelist",
        "pipe,cache",
        "-format_whitelist",
        format,
        "-f",
        format,
    ]);
    if format == "mov" {
        cmd.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
    }
    cmd.args([
        "-i",
        "cache:pipe:0",
        "-map",
        "0:a:0",
        "-vn",
        "-sn",
        "-dn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
        "-f",
        "s16le",
        "pipe:1",
    ]);
    let mut child = cmd.spawn().map_err(|_| DECODE)?;
    let stdin = child.stdin.take().ok_or(DECODE)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or(DECODE)?
        .take(PCM_LIMIT as u64 + 1);
    let mut pcm = Vec::new();
    let read = async {
        let bytes = stdout.read_to_end(&mut pcm).await.map_err(|_| DECODE)?;
        if bytes > PCM_LIMIT {
            return Err("音频超过转写时长上限");
        }
        if bytes < 2 || bytes % 2 != 0 {
            return Err(DECODE);
        }
        Ok(bytes)
    };
    let (source, size) = tokio::try_join!(feed(db, store, &row, stdin), read)?;
    if !child.wait().await.map_err(|_| DECODE)?.success() {
        return Err(DECODE);
    }
    let digest = format!("{:x}", Sha256::digest(&pcm));
    let receipt = json!({"resourceFingerprint":fingerprint,"sourceSha256":source,"audioSha256":digest,"samples":size/2});
    Ok((receipt, pcm))
}

static DECODER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

async fn audio(
    db: &Database,
    store: &LocalResourceStore,
    speech: &Value,
) -> Check<(Value, Vec<u8>)> {
    let _permit = DECODER.acquire().await.map_err(|_| DECODE)?;
    tokio::time::timeout(Duration::from_secs(120), decode(db, store, speech))
        .await
        .map_err(|_| "转写音轨解码超时")?
}

pub async fn probe(db: &Database, store: &LocalResourceStore, speech: &Value) -> Check<Value> {
    Ok(audio(db, store, speech).await?.0)
}

pub use beeftv_core::timeline::timestamp;

fn parse(bytes: &[u8]) -> Check<Value> {
    let invalid = "未识别到带时间的字幕，请检查素材是否包含语音";
    let response = serde_json::from_slice::<Value>(bytes).map_err(|_| invalid)?;
    let mut segments = vec![];
    let mut srt = String::new();
    for seg in response["segments"].as_array().ok_or(invalid)? {
        let text = string(&seg["text"]).trim();
        if text.is_empty() {
            continue;
        }
        let ms = |v: &Value| {
            v.as_f64()
                .filter(|v| (0.0..=43200.).contains(v))
                .map(|v| (v * 1000.).round() as i64)
                .ok_or(invalid)
        };
        let start = ms(&seg["start"])?;
        let end = ms(&seg["end"])?;
        if end <= start {
            return Err(invalid);
        }
        segments.push(json!({"startMs":start,"endMs":end,"text":text}));
        srt.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            segments.len(),
            timestamp(start),
            timestamp(end),
            text
        ));
    }
    if segments.is_empty() {
        return Err(invalid);
    }
    Ok(json!({"segments":segments,"language":string(&response["language"]),"srt":srt}))
}

fn multipart(pcm: &[u8], language: &str, model: &str) -> (String, Vec<u8>) {
    let boundary = format!("beeftv-{}", Uuid::new_v4());
    let mut body = Vec::with_capacity(pcm.len() + 2048);
    let n = pcm.len() as u32;
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(b"RIFF");
    body.extend_from_slice(&(n + 36).to_le_bytes());
    body.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    body.extend_from_slice(&16000u32.to_le_bytes());
    body.extend_from_slice(&32000u32.to_le_bytes());
    body.extend_from_slice(b"\x02\0\x10\0data");
    body.extend_from_slice(&n.to_le_bytes());
    body.extend_from_slice(pcm);
    for (key, value) in [
        ("model", model),
        ("language", language),
        ("response_format", "verbose_json"),
    ] {
        if !value.is_empty() {
            body.extend_from_slice(
                format!(
                    "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}"
                )
                .as_bytes(),
            )
        }
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

async fn execute(
    db: &Database,
    task: &TaskRow,
    input: &Value,
    store: &LocalResourceStore,
) -> Result<Value, TaskRunError> {
    let reject = |message: &str| TaskRunError::failed("REQUEST_NOT_SENT", message);
    let speech = &input["speech"];
    let personal = task.task_type == "timeline_transcription";
    if personal {
        if speech["workspaceId"] != task.user_id
            || speech["resourceId"] != input["resourceId"]
            || speech["model"] != input["model"]
            || speech.get("teamId").is_some()
        {
            return Err(reject("个人转写任务与原请求不匹配"));
        }
        let mut conn = db
            .pool()
            .acquire()
            .await
            .map_err(|_| reject("转写数据库不可用"))?;
        beeftv_db::repo_timeline::require_scope_in(&mut conn, &task.user_id, &task.project_id)
            .await
            .map_err(|_| reject("转写项目或画布已变更"))?;
    } else if speech["teamId"] != task.user_id
        || speech["canvasId"] != task.project_id
        || speech.get("workspaceId").is_some()
    {
        return Err(reject(CHANGED));
    }
    let (receipt, pcm) = audio(db, store, speech).await.map_err(reject)?;
    if (personal && receipt["resourceFingerprint"] != speech["resourceFingerprint"])
        || (!personal && receipt != speech["receipt"])
        || target(db, speech).await.map_err(reject)?.1 != receipt["resourceFingerprint"]
    {
        return Err(reject(CHANGED));
    }
    let cloud = task.task_type == "team_transcription"
        || (personal && !string(&speech["model"]).is_empty());
    let (url, model, key) = if cloud {
        let system = connection::system_dir(db.data_dir());
        let dir = if personal || speech["hosted"] == false {
            db.data_dir()
        } else {
            &system
        };
        let credential = connection::resolve(dir).map_err(|_| reject("转写连接不可用"))?;
        if personal {
            let connection =
                connection::Snapshot::load(dir).map_err(|_| reject("转写目录不可用"))?;
            let supported = connection.acked
                && connection.status == "connected"
                && connection.catalog.as_ref().is_some_and(|catalog| {
                    catalog["connectionFingerprint"] == speech["connectionFingerprint"]
                        && catalog["targetFingerprint"] == speech["targetFingerprint"]
                        && catalog["models"].as_array().is_some_and(|models| {
                            models.iter().any(|m| {
                                m["id"] == speech["model"]
                                    && m["supportedEndpointTypes"].as_array().is_some_and(
                                        |endpoints| {
                                            endpoints.iter().any(|e| e == "audio.transcriptions")
                                        },
                                    )
                            })
                        })
                });
            if !supported {
                return Err(reject("转写模型已停用或官方连接已变化"));
            }
        }
        let (connection, target) = credential.fingerprints();
        let model = string(&speech["model"]);
        if model.is_empty()
            || speech["connectionFingerprint"] != connection
            || speech["targetFingerprint"] != target
        {
            return Err(reject(CHANGED));
        }
        (
            format!(
                "{}/v1/audio/transcriptions",
                credential.base_url.trim_end_matches("/v1")
            ),
            model,
            credential.api_key,
        )
    } else {
        let base = local_config().map_err(reject)?;
        if speech["serviceFingerprint"] != sha256_hex(&base) {
            return Err(reject("本地转写服务配置已变化"));
        }
        (format!("{base}/inference"), "", "".to_string())
    };
    let client = SafeHttpClient::from_env()
        .and_then(|c| c.for_origin(&url))
        .map_err(|_| reject("转写服务地址不可用"))?;
    let (boundary, body) = multipart(&pcm, string(&speech["language"]), model);
    drop(pcm);
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-type",
        HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
            .map_err(|_| reject("转写参数错误"))?,
    );
    if cloud {
        let mut secret = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| reject("转写密钥格式无效"))?;
        secret.set_sensitive(true);
        headers.insert("authorization", secret);
    }
    let unknown = || {
        TaskRunError::failed(
            if cloud {
                "SUBMISSION_UNKNOWN"
            } else {
                "TRANSCRIPTION_FAILED"
            },
            "转写服务未返回可核对的结果",
        )
    };
    let mut response = client
        .send_json(Method::POST, &url, headers, Some(body))
        .await
        .map_err(|_| unknown())?;
    if !response.status().is_success() {
        return Err(unknown());
    }
    let mut result = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unknown())? {
        if result.len() + chunk.len() > 8 << 20 {
            return Err(unknown());
        }
        result.extend_from_slice(&chunk);
    }
    parse(&result).map_err(|message| {
        TaskRunError::failed(
            if cloud {
                "SUBMISSION_UNKNOWN"
            } else {
                "TRANSCRIPTION_FAILED"
            },
            message,
        )
    })
}

pub(super) async fn run(
    db: &Database,
    task: &TaskRow,
    input: &Value,
    storage: &LocalResourceStore,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Value, TaskRunError> {
    if *cancel.borrow() {
        return Err(TaskRunError::Cancelled);
    }
    tokio::select! {
        result=execute(db,task,input,storage)=>result,
        _=cancel.changed()=>Err(TaskRunError::Cancelled),
    }
}
