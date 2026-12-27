//! Read only files resolved by owned canvas/asset links. Never forward caller paths to media tools.
use super::*;
use axum::body::{Bytes, to_bytes};
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_media::{
    ffmpeg::resolve_ffmpeg,
    probe::{MediaMetadata, probe_local},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{Cursor, Write},
    path::PathBuf,
    time::Duration,
};

const MEDIA_LIMIT: usize = 256 * 1024 * 1024;
async fn bytes(s: &AppState, id: &str) -> Result<Bytes> {
    let resp = crate::routes_resources::serve_resource(s, id, &Default::default(), true).await?;
    if !resp.status().is_success() {
        return Err(issue(409, "media_unavailable", "无法读取指定资源"));
    }
    to_bytes(resp.into_body(), MEDIA_LIMIT)
        .await
        .map_err(|_| issue(413, "media_too_large", "媒体超出单次读取限制"))
}

mod timeline;

pub(super) async fn timeline(s: &AppState, p: &Value) -> Result<Value> {
    let row = queries::canvas_row(s, required(p, "canvasId")?).await?;
    if p["expectedRevision"] != row.revision {
        return Err(issue(
            409,
            "revision_conflict",
            "画布版本已变化，请重新读取",
        ));
    }
    timeline::resolve(s, &canvas_row_to_frontend_project(&row), p).await
}

pub(super) async fn create(s: &AppState, op: &Operation, p: &Value) -> Result<Value> {
    let row = queries::canvas_row(s, required(p, "canvasId")?).await?;
    if p["expectedRevision"] != row.revision {
        return Err(issue(
            409,
            "revision_conflict",
            "画布版本已变化，请重新读取",
        ));
    }
    let doc = canvas_row_to_frontend_project(&row);
    if op.op == "canvas.timeline.render" {
        let timeline = timeline::resolve(s, &doc, &json!({"timeline":doc["timeline"]})).await?;
        let options = if p["options"].is_null() {
            timeline["output"].clone()
        } else {
            p["options"].clone()
        };
        let task = crate::routes_timeline::render(
            State(s.clone()),
            Json(json!({"projectId":row.id,"timeline":timeline,
            "options":options,"clientOperationId":format!("assistant-render:{}",op.id)})),
        )
        .await?
        .0
        .data;
        let task = serde_json::to_value(task).map_err(AppError::internal)?;
        return Ok(
            json!({"taskId":task["id"],"status":task["status"],"canvasId":row.id,"sourceRevision":row.revision,
            "local":true,"charged":false}),
        );
    }
    export(s, &row, doc).await
}

fn archive_refs(v: &Value, out: &mut BTreeSet<String>) -> Result<()> {
    match v {
        Value::Array(items) => {
            for item in items {
                archive_refs(item, out)?
            }
        }
        Value::Object(fields) => {
            if !text(v, "drawingId").is_empty() {
                return Err(issue(
                    409,
                    "drawing_required",
                    "含画板的工程请从画布导出完整绘图",
                ));
            }
            let key = text(v, "storageKey");
            if !key.is_empty() {
                let id = key
                    .strip_prefix("resource:")
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| AppError::bad_request("工程仍有未上传的本机素材"))?;
                out.insert(id.to_owned());
            }
            for child in fields.values() {
                archive_refs(child, out)?
            }
        }
        _ => {}
    }
    Ok(())
}
async fn export(s: &AppState, row: &CanvasProjectRow, mut doc: Value) -> Result<Value> {
    let mut refs = BTreeSet::new();
    archive_refs(&doc, &mut refs)?;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut files = Vec::new();
    let mut total = 0;
    for (index, id) in refs.iter().enumerate() {
        let r = queries::ready(s, id).await?;
        let data = bytes(s, id).await?;
        total += data.len();
        if total > MEDIA_LIMIT {
            return Err(issue(413, "archive_too_large", "工程素材超过单次归档限制"));
        }
        let ext = match r.mime_type.as_str() {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/png" => "png",
            "video/mp4" => "mp4",
            "audio/wav" => "wav",
            "audio/mpeg" => "mp3",
            _ => "bin",
        };
        let name = format!("projects/0/files/{index:04}.{ext}");
        zip.start_file(&name, options).map_err(AppError::internal)?;
        zip.write_all(&data).map_err(AppError::internal)?;
        files.push(json!({"storageKey":format!("resource:{id}"),"path":name,"mimeType":r.mime_type,"bytes":data.len()}))
    }
    doc.as_object_mut().unwrap().remove("folderId");
    beeftv_core::model_config::hide(&mut doc);
    zip.start_file("projects.json", options)
        .map_err(AppError::internal)?;
    serde_json::to_writer(
        &mut zip,
        &json!({"app":"infinite-canvas","version":4,"exportedAt":chrono::Utc::now().to_rfc3339(),
        "projects":[{"project":doc,"files":files}]}),
    )
    .map_err(AppError::internal)?;
    let data = zip.finish().map_err(AppError::internal)?.into_inner();
    let id = Uuid::new_v4().to_string();
    let stored = s
        .storage
        .put_bytes(
            &s.workspace_id,
            &id,
            Some("BeefTV-project.zip"),
            Some("application/zip"),
            &data,
        )
        .await
        .map_err(AppError::internal)?;
    let r = crate::routes_resources::persist_resource(s, &id, stored, 0, 0, 0).await?;
    let name = row
        .title
        .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
    Ok(
        json!({"canvasId":row.id,"sourceRevision":row.revision,"resourceId":id,"storageKey":format!("resource:{id}"),
        "fileName":format!("{name}.zip"),"mimeType":r.mime_type,"bytes":r.size,"local":true,"charged":false,"editable":true}),
    )
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
fn part(kind: &str, mime: &str, data: &[u8], source: &Value) -> Value {
    json!({"type":kind,"mimeType":mime,"data":STANDARD.encode(data),"sha256":digest(data),"source":source})
}

fn image_read(data: Bytes, source: Value, p: Value, overview: bool) -> Result<Value> {
    if p["startMs"].as_i64().unwrap_or(0) != 0
        || p["endMs"].as_i64().unwrap_or(0) != 0
        || !matches!(text(&p, "mode"), "" | "frames")
    {
        return Err(AppError::bad_request("图片不接受连续影音区间").into());
    }
    let mut reader = image::ImageReader::new(Cursor::new(&data))
        .with_guessed_format()
        .map_err(AppError::internal)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let mut img = reader
        .decode()
        .map_err(|_| AppError::bad_request("无法解码该图片"))?;
    let (w, h) = (img.width(), img.height());
    let mut view = "original";
    if let Some(crop) = p.get("imageCrop") {
        let x = crop["x"].as_f64().unwrap_or(-1.);
        let y = crop["y"].as_f64().unwrap_or(-1.);
        let width = crop["width"].as_f64().unwrap_or(0.);
        let height = crop["height"].as_f64().unwrap_or(0.);
        if overview
            || x < 0.
            || y < 0.
            || width <= 0.
            || height <= 0.
            || x + width > 1.
            || y + height > 1.
        {
            return Err(issue(400, "invalid_image_crop", "裁剪范围无效"));
        }
        let left = (x * w as f64).floor() as u32;
        let top = (y * h as f64).floor() as u32;
        img = img.crop_imm(
            left,
            top,
            ((x + width) * w as f64).ceil() as u32 - left,
            ((y + height) * h as f64).ceil() as u32 - top,
        );
        view = "crop";
    } else if overview && (w > 1024 || h > 1024 || data.len() > 3 << 20) {
        img = img.thumbnail(1024, 1024);
        view = "preview";
    }
    let mut output = Cursor::new(Vec::new());
    img.write_to(&mut output, image::ImageFormat::Png)
        .map_err(AppError::internal)?;
    if output.get_ref().len() > 3 << 20 {
        return Err(issue(413, "image_too_large", "请缩小局部图片裁剪范围"));
    }
    Ok(
        json!({"source":source,"durationMs":0,"hasVideo":true,"hasAudio":false,
        "image":{"view":view,"width":img.width(),"height":img.height(),"originalWidth":w,"originalHeight":h,
            "inspectable":true,"crop":p["imageCrop"]},"content":[part("image","image/png",output.get_ref(),&source)]}),
    )
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn seconds(ms: i64) -> String {
    format!("{:.3}", ms as f64 / 1000.)
}
async fn run(path: &Temp, args: &[&str], offset: i64, duration: i64, log: bool) -> Result<Vec<u8>> {
    let bin = resolve_ffmpeg()
        .map_err(|_| issue(412, "media_ffmpeg_unavailable", "工作区未安装 FFmpeg"))?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.kill_on_drop(true).args([
        "-nostdin",
        "-hide_banner",
        "-threads",
        "1",
        "-v",
        if log { "info" } else { "error" },
        "-protocol_whitelist",
        "file,pipe",
        "-ss",
        &seconds(offset),
    ]);
    if log && duration > 0 {
        cmd.args(["-t", &seconds(duration)]);
    }
    cmd.arg("-i").arg(&path.0);
    if duration > 0 {
        cmd.args(["-t", &seconds(duration)]);
    }
    let output = tokio::time::timeout(Duration::from_secs(70), cmd.args(args).output())
        .await
        .map_err(|_| issue(504, "media_timeout", "处理素材超时"))?
        .map_err(AppError::internal)?;
    if !output.status.success() || (!log && output.stdout.is_empty()) {
        return Err(issue(422, "media_decode_failed", "无法检查该媒体片段"));
    }
    Ok(if log { output.stderr } else { output.stdout })
}

mod evidence;
async fn video_read(
    path: &Temp,
    mut source: Value,
    op: &str,
    p: &Value,
    facts: &MediaMetadata,
) -> Result<Value> {
    let overview = op == "media.overview";
    let check = op == "media.check";
    let start = if overview {
        0
    } else {
        p["startMs"].as_i64().unwrap_or_default()
    };
    let end = if overview || check && start == 0 && p["endMs"].as_i64().unwrap_or(0) == 0 {
        facts.duration_ms
    } else {
        p["endMs"].as_i64().unwrap_or_default()
    };
    if start < 0 || end <= start || end > facts.duration_ms {
        return Err(issue(
            400,
            "invalid_media_interval",
            "片段区间必须位于素材时长内",
        ));
    }
    if !overview && end - start > if check { 300_000 } else { 15_000 } {
        return Err(issue(
            400,
            "media_interval_too_long",
            "自动检查最多五分钟，截取最多十五秒",
        ));
    }
    source["startMs"] = json!(start);
    source["endMs"] = json!(end);
    let mut result = json!({"source":source,"durationMs":facts.duration_ms,"hasVideo":facts.has_video,"hasAudio":facts.has_audio,"content":[]});
    if check {
        evidence::measure(path, &mut result, start, end, facts).await?;
        return Ok(result);
    }
    let mut mode = text(p, "mode");
    if overview || mode.is_empty() {
        mode = if op == "media.review" {
            "video"
        } else {
            "frames"
        };
    }
    let mut parts = Vec::new();
    if mode == "frames" {
        if !facts.has_video && !overview {
            return Err(issue(400, "media_no_video", "素材没有可用画面"));
        }
        let n = if overview { 3 } else { 4 };
        if facts.has_video {
            for i in 0..n {
                let at = start + (end - start) * (i * 2 + 1) / (2 * n);
                let bytes = run(
                    path,
                    &[
                        "-frames:v",
                        "1",
                        "-vf",
                        "scale=640:640:force_original_aspect_ratio=decrease",
                        "-threads",
                        "1",
                        "-f",
                        "image2pipe",
                        "-c:v",
                        "mjpeg",
                        "pipe:1",
                    ],
                    at,
                    0,
                    false,
                )
                .await?;
                let mut frame = source.clone();
                frame["startMs"] = json!(at);
                frame["endMs"] = json!(at);
                frame["timestampKind"] = json!("requested_seek");
                parts.push(part("image", "image/jpeg", &bytes, &frame))
            }
        }
    } else if mode == "audio" && facts.has_audio {
        let bytes = run(
            path,
            &[
                "-vn",
                "-ac",
                "1",
                "-ar",
                "24000",
                "-c:a",
                "pcm_s16le",
                "-f",
                "wav",
                "pipe:1",
            ],
            start,
            end - start,
            false,
        )
        .await?;
        let bytes = beeftv_agent::attachments::canonical_wav(&bytes)?;
        parts.push(part("media", "audio/wav", &bytes, &source));
    } else if mode == "video" && facts.has_video {
        let bytes = run(
            path,
            &[
                "-vf",
                "scale=640:-2",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-preset",
                "fast",
                "-crf",
                "27",
                "-c:a",
                "aac",
                "-b:a",
                "96k",
                "-fs",
                "8388609",
                "-movflags",
                "frag_keyframe+empty_moov",
                "-f",
                "mp4",
                "pipe:1",
            ],
            start,
            end - start,
            false,
        )
        .await?;
        parts.push(part("media", "video/mp4", &bytes, &source));
    } else if mode == "video" {
        return Err(issue(400, "media_no_video", "素材没有可用画面"));
    } else if mode == "audio" {
        return Err(issue(400, "media_no_audio", "素材没有音轨"));
    } else {
        return Err(issue(
            400,
            "invalid_media_mode",
            "素材不包含所需的音轨或画面",
        ));
    }
    evidence::check_size(&parts)?;
    result["content"] = Value::Array(parts);
    Ok(result)
}

pub(super) async fn read(s: &AppState, op: &str, p: &Value) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(90), inspect(s, op, p))
        .await
        .map_err(|_| issue(504, "media_timeout", "读取媒体证据超时"))?
}

async fn inspect(s: &AppState, op: &str, p: &Value) -> Result<Value> {
    if op != "media.overview" && p.get("evidence").is_some() {
        return Err(issue(400, "invalid_media_evidence", "只有概览支持组合证据"));
    }
    let canvas = queries::canvas_row(s, required(p, "canvasId")?).await?;
    let node = text(p, "nodeId");
    let asset = text(p, "assetId");
    let target = match (node.is_empty(), asset.is_empty()) {
        (false, true) => canvas::node(&canvas_row_to_frontend_project(&canvas), node)?.clone(),
        (true, false) => crate::routes_assets::asset_row_to_view(&queries::asset(s, asset).await?),
        _ => {
            return Err(issue(
                400,
                "invalid_media_target",
                "请选择一个画布节点或素材",
            ));
        }
    };
    let ids = queries::resource_ids(&target);
    let id = match text(p, "resourceId") {
        "" if ids.len() == 1 => ids.first().unwrap(),
        "" => return Err(issue(400, "media_resource_required", "请明确选择关联资源")),
        id if ids.contains(id) => id,
        _ => {
            return Err(issue(
                403,
                "media_not_referenced",
                "指定节点或素材未关联该资源",
            ));
        }
    };
    let row = queries::ready(s, id).await?;
    if row.size > MEDIA_LIMIT as i64 {
        return Err(issue(412, "media_too_large", "媒体超过 256 MiB 上限"));
    }
    if !matches!(row.kind.as_str(), "image" | "video" | "audio") {
        return Err(issue(400, "invalid_media_target", "不支持此类型素材"));
    }
    let data = bytes(s, id).await?;
    let version = digest(&data);
    let expected = text(p, "expectedVersion");
    if op != "media.overview" && expected.is_empty() {
        return Err(issue(
            400,
            "media_version_required",
            "请先读取概览并提供素材版本",
        ));
    }
    if !expected.is_empty() && expected != version {
        return Err(issue(
            409,
            "stale_media_version",
            "素材内容已变化，请重新读取 overview",
        ));
    }
    let source = json!({"canvasId":canvas.id,"assetId":asset,"nodeId":node,"resourceId":id,"version":version,"startMs":0,"endMs":0});
    if row.kind == "image" {
        if p.get("evidence").is_some() {
            return Err(issue(
                400,
                "invalid_media_interval",
                "图片不支持连续影音证据区间",
            ));
        }
        if !matches!(op, "media.overview" | "media.inspect") {
            return Err(AppError::bad_request("请选择影音素材").into());
        }
        let params = p.clone();
        let overview = op == "media.overview";
        return tokio::task::spawn_blocking(move || image_read(data, source, params, overview))
            .await
            .map_err(AppError::internal)?;
    }
    if p.get("imageCrop").is_some() {
        return Err(issue(400, "invalid_image_crop", "裁剪只支持图片"));
    }
    if !evidence::media_container(&data) {
        return Err(issue(
            415,
            "media_format_unsupported",
            "只支持自包含的影音文件",
        ));
    }
    let dir = s.db.data_dir().join("tmp");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(AppError::internal)?;
    let path = Temp(dir.join(format!("inspect-{}", Uuid::new_v4())));
    tokio::fs::write(&path.0, data)
        .await
        .map_err(AppError::internal)?;
    let facts = probe_local(&path.0)
        .await
        .map_err(|_| issue(422, "media_probe_failed", "无法识别素材"))?;
    if let Some(e) = p.get("evidence") {
        return evidence::bundle(&path, &source, e, &facts).await;
    }
    video_read(&path, source, op, p, &facts).await
}

pub(super) mod review;
