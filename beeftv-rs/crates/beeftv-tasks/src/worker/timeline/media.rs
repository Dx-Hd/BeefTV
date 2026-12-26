use super::{
    Check, Database, Job, LocalResourceStore, Media, MediaMetadata, Plan, ResourceRow, TaskRow,
    TaskRunError, fail, repo, timeline, transcription,
};
use beeftv_media::{ffmpeg::resolve_ffprobe, probe, r2};
use beeftv_providers::client::SafeHttpClient;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use uuid::Uuid;

pub(super) async fn write_source(
    db: &Database,
    store: &LocalResourceStore,
    row: &ResourceRow,
    path: &Path,
) -> Check<()> {
    if row.provider == "local" {
        let invalid = || fail("本地素材路径无效");
        let source = store.resolve_path(&row.object_key).map_err(|_| invalid())?;
        let root = fs::canonicalize(store.root())
            .await
            .map_err(|_| invalid())?;
        if !fs::symlink_metadata(&source)
            .await
            .map_err(|_| invalid())?
            .file_type()
            .is_file()
            || !fs::canonicalize(&source)
                .await
                .map_err(|_| invalid())?
                .starts_with(root)
        {
            return Err(invalid());
        }
    }
    let mut dst = fs::File::create_new(path)
        .await
        .map_err(|_| fail("无法创建本地素材缓存"))?;
    let digest = transcription::feed(db, store, row, &mut dst)
        .await
        .map_err(|_| fail("读取工作区素材失败，请检查原文件"))?;
    dst.flush()
        .await
        .map_err(|_| fail("无法保存本地素材缓存"))?;
    let expected = row.etag.trim_matches('"');
    if expected.len() == 64
        && expected.bytes().all(|b| b.is_ascii_hexdigit())
        && !expected.eq_ignore_ascii_case(&digest)
    {
        return Err(fail("素材内容已变化，请重新上传后导出"));
    }
    Ok(())
}

async fn audio_facts(path: &Path, demuxer: &str) -> Check<MediaMetadata> {
    let mut cmd = Command::new(resolve_ffprobe().map_err(|_| fail("服务端未安装 FFprobe"))?);
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            demuxer,
            "-show_entries",
            "stream=codec_type,duration:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let response = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| fail("音频素材探测超时"))?
        .map_err(|_| fail("音频素材探测失败"))?;
    if !response.status.success() {
        return Err(fail("音频素材不可读取"));
    }
    probe::parse_probe_json(&response.stdout).map_err(|_| fail("音频素材不可读取"))
}

pub(super) async fn source(
    db: &Database,
    store: &LocalResourceStore,
    row: &ResourceRow,
    dir: &Path,
    index: usize,
) -> Check<Media> {
    let mut name = format!("input{index}.bin");
    let path = dir.join(&name);
    write_source(db, store, row, &path).await?;
    let mut demuxer = None;
    let facts = match row.kind.as_str() {
        "video" => probe::probe_video(&path)
            .await
            .map_err(|_| fail("视频素材探测失败"))?,
        "audio" => {
            let format =
                transcription::demuxer(&row.mime_type).map_err(|_| fail("不支持的音频素材格式"))?;
            demuxer = Some(format);
            audio_facts(&path, format).await?
        }
        "image" => {
            let mut header = [0u8; 64];
            let mut file = fs::File::open(&path)
                .await
                .map_err(|_| fail("图片素材无法读取"))?;
            let n = file
                .read(&mut header)
                .await
                .map_err(|_| fail("图片素材无法读取"))?;
            drop(file);
            let ext = match image::guess_format(&header[..n]) {
                Ok(image::ImageFormat::Png) => "png",
                Ok(image::ImageFormat::Jpeg) => "jpg",
                Ok(image::ImageFormat::WebP) => "webp",
                Ok(image::ImageFormat::Gif) => "gif",
                Ok(image::ImageFormat::Bmp) => "bmp",
                Ok(image::ImageFormat::Tiff) => "tiff",
                Ok(image::ImageFormat::Avif) => "avif",
                _ => return Err(fail("不支持的图片素材格式")),
            };
            name = format!("input{index}.{ext}");
            fs::rename(path, dir.join(&name))
                .await
                .map_err(|_| fail("图片缓存不可用"))?;
            MediaMetadata::default()
        }
        _ => return Err(fail("时间线素材类型无效")),
    };
    Ok(Media {
        name,
        demuxer,
        facts,
    })
}

pub(super) async fn verify(path: &Path, plan: &Plan) -> Check<MediaMetadata> {
    let facts = probe::probe_video(path)
        .await
        .map_err(|_| fail("渲染结果不可读取"))?;
    let expected = &plan.output;
    if !facts.has_video
        || !facts.has_audio
        || facts.video_codec != "h264"
        || i64::from(facts.width) != expected.width
        || i64::from(facts.height) != expected.height
    {
        return Err(fail("渲染结果缺少音视频轨或画面尺寸不符"));
    }
    let tolerance = 250.max((1000 + expected.fps - 1) / expected.fps + 100);
    if facts.duration_ms <= 0 || (facts.duration_ms - plan.duration_ms).abs() > tolerance {
        return Err(fail("渲染结果时长与时间线不符"));
    }
    Ok(facts)
}

async fn save_local(
    store: &LocalResourceStore,
    owner: &str,
    id: &str,
    path: &Path,
) -> Check<beeftv_media::storage::StoredObject> {
    let io = |_| fail("写入成片失败，请检查工作区存储空间");
    let mut src = fs::File::open(path)
        .await
        .map_err(|_| fail("读取成片失败"))?;
    let mut writer = store
        .begin_stream_write(owner, id, Some(timeline::FILE_NAME), Some("video/mp4"))
        .await
        .map_err(io)?;
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = src.read(&mut buf).await.map_err(|_| fail("读取成片失败"))?;
        if n == 0 {
            break;
        }
        writer.write_chunk(&buf[..n]).await.map_err(io)?;
    }
    writer.finish().await.map_err(io)
}

pub(super) async fn publish(
    db: &Database,
    task: &TaskRow,
    store: &LocalResourceStore,
    job: Job,
) -> Check<()> {
    let mut staged = None;
    let mut remote = None;
    let file = if let Some((path, metadata)) = job.output {
        let cfg = r2::load_config(db.data_dir()).map_err(|_| fail("无法读取资源存储设置"))?;
        let id = Uuid::new_v4().to_string();
        let stored = save_local(store, &task.user_id, &id, &path).await?;
        let mut key = stored.object_key.clone();
        let mut public_url = String::new();
        let (provider, endpoint, bucket) = if cfg.enabled {
            key = format!("beeftv/resources/{}/{}", task.user_id, stored.object_key);
            let client = SafeHttpClient::from_env();
            let upload = match &client {
                Ok(client) => r2::upload_stored(client, &cfg, &key, &stored).await.ok(),
                Err(_) => None,
            };
            let _ = store.delete_object(&stored.object_key).await;
            let (Ok(client), Some((_, url))) = (client, upload) else {
                return Err(fail("成片写入对象存储失败"));
            };
            public_url = url;
            let location = ("s3", cfg.endpoint.clone(), cfg.bucket.clone());
            remote = Some((client, cfg, key.clone()));
            location
        } else {
            staged = Some(stored.object_key);
            ("local", String::new(), String::new())
        };
        let row = repo::CreateResourceInput {
            id: Some(id),
            kind: "video".into(),
            provider: provider.into(),
            object_key: key,
            public_url,
            mime_type: "video/mp4".into(),
            size: stored.size,
            width: i64::from(metadata.width),
            height: i64::from(metadata.height),
            duration_ms: metadata.duration_ms,
            etag: stored.etag,
        };
        Some(timeline::RenderFile {
            row,
            endpoint,
            bucket,
        })
    } else {
        None
    };
    let result = timeline::finish(
        db.pool(),
        task,
        timeline::Completion {
            sources: &job.sources,
            source_hash: &job.signature,
            subtitle_srt: &job.plan.subtitle_srt,
            file,
            previous: job.previous.as_ref(),
        },
    )
    .await;
    if matches!(result, Ok(true)) {
        return Ok(());
    }
    if let Some(key) = staged
        && store.delete_object(&key).await.is_err()
    {
        tracing::warn!("未能清除未登记的本地成片");
    }
    if let Some((client, cfg, key)) = remote
        && r2::delete_object(&client, &cfg, &key).await.is_err()
    {
        tracing::warn!("未能清除未登记的对象存储成片");
    }
    match result {
        Ok(_) => Err(TaskRunError::Cancelled),
        Err(_) => Err(fail("无法保存成片，请检查项目状态和源素材")),
    }
}
