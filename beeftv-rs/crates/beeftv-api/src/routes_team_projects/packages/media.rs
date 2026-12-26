use super::{AppError, AppState, Value, db::Media, invalid};
use crate::routes_resources::maybe_offload_to_r2;
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_media::{probe, r2, storage::StoredObject};
use beeftv_providers::client::SafeHttpClient;
use image::{ImageFormat, ImageReader};
use std::io::Cursor;
use uuid::Uuid;

pub(super) struct Input {
    pub key: String,
    pub data: Vec<u8>,
    pub mime: String,
    width: i64,
    height: i64,
    duration_ms: i64,
}

fn dimensions(data: &[u8], format: ImageFormat) -> Result<(i64, i64), AppError> {
    let (w, h) = ImageReader::with_format(Cursor::new(data), format)
        .into_dimensions()
        .map_err(|_| invalid())?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 16_000_000 {
        return Err(invalid());
    }
    ImageReader::with_format(Cursor::new(data), format)
        .decode()
        .map_err(|_| invalid())?;
    Ok((w.into(), h.into()))
}

impl Input {
    pub fn parse(key: &str, mime: &str, data: &[u8]) -> Result<Self, AppError> {
        let (mut width, mut height, mut duration_ms) = (0, 0, 0);
        match mime {
            "image/png" | "image/webp" | "image/jpeg" => {
                let format = ImageFormat::from_mime_type(mime).ok_or_else(invalid)?;
                (width, height) = dimensions(data, format)?;
            }
            "audio/wav" | "audio/x-wav" => duration_ms = wav_duration(data).ok_or_else(invalid)?,
            "audio/mpeg" => duration_ms = mp3_duration(data).ok_or_else(invalid)?,
            "video/mp4" if data.get(4..8) == Some(b"ftyp") => {}
            "video/webm" if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) => {}
            _ => return Err(invalid()),
        }
        Ok(Self {
            key: key.into(),
            mime: mime.into(),
            data: data.to_vec(),
            width,
            height,
            duration_ms,
        })
    }
}

fn wav_duration(data: &[u8]) -> Option<i64> {
    let word = |i| Some(u16::from_le_bytes(data.get(i..i + 2)?.try_into().ok()?) as u64);
    let number = |i| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?) as u64);
    if !data.starts_with(b"RIFF")
        || number(4)? + 8 != data.len() as u64
        || data.get(8..12)? != b"WAVE"
    {
        return None;
    }
    let (mut i, mut format, mut size) = (12, None, None);
    while i < data.len() {
        let len = number(i + 4)?;
        let end = i + 8 + len as usize + (len as usize & 1);
        if end > data.len() {
            return None;
        }
        match data.get(i..i + 4)? {
            b"fmt " => {
                if format.is_some() || len < 16 {
                    return None;
                }
                let (tag, c, rate, br, align, bits) = (
                    word(i + 8)?,
                    word(i + 10)?,
                    number(i + 12)?,
                    number(i + 16)?,
                    word(i + 20)?,
                    word(i + 22)?,
                );
                if !(1..=8).contains(&c)
                    || !(8000..=192000).contains(&rate)
                    || !matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32 | 64))
                    || align != c * bits / 8
                    || br != rate * align
                {
                    return None;
                }
                format = Some((rate, align));
            }
            b"data" if size.is_some() => return None,
            b"data" => size = Some(len),
            _ => {}
        }
        i = end;
    }
    let (rate, align) = format?;
    if size? % align != 0 {
        return None;
    }
    let ms = (size? / align * 1000 + rate / 2) / rate;
    (ms > 0).then_some(ms as i64)
}

// 按 Layer III 帧长遍历至文件末尾，不能凭扩展名或 ID3 标签判断完整性。
fn mp3_duration(mut data: &[u8]) -> Option<i64> {
    if data.starts_with(b"ID3") {
        let tag = data.get(..10)?;
        if !(2..=4).contains(&tag[3]) || tag[4] == 255 || tag[6..].iter().any(|&n| n >= 128) {
            return None;
        }
        let len = tag[6..]
            .iter()
            .fold(0usize, |n, &b| (n << 7) | usize::from(b));
        data = data.get(10 + len..)?;
    }
    if data.len() >= 128 && data[data.len() - 128..].starts_with(b"TAG") {
        data = &data[..data.len() - 128];
    }
    let (mut first, mut count, mut samples) = (None, 0, 0i64);
    let total = data.len();
    let mut declared = None;
    while !data.is_empty() {
        let header = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
        let v = (header >> 19) & 3;
        let idx = ((header >> 12) & 15) as usize;
        if header & 0xffe00000 != 0xffe00000
            || v == 1
            || ((header >> 17) & 3) != 1
            || idx == 0
            || idx == 15
        {
            return None;
        }
        let rate = [44100, 48000, 32000].get(((header >> 10) & 3) as usize)?
            / match v {
                3 => 1,
                2 => 2,
                _ => 4,
            };
        let mono = (header >> 6) & 3 == 3;
        if first
            .replace((rate, v, mono))
            .is_some_and(|f| f != (rate, v, mono))
        {
            return None;
        }
        let (bitrate, frames) = if v == 3 {
            (
                [
                    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
                ][idx],
                1152usize,
            )
        } else {
            (
                [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160][idx],
                576usize,
            )
        };
        let len = frames / 8 * bitrate * 1000 / rate + ((header >> 9) & 1) as usize;
        let frame = data.get(..len)?;
        let info = 4
            + if header & (1 << 16) == 0 { 2 } else { 0 }
            + match (v, mono) {
                (3, false) => 32,
                (3, true) | (_, false) => 17,
                _ => 9,
            };
        if info > len {
            return None;
        }
        if count == 0 && matches!(frame.get(info..info + 4), Some(b"Xing" | b"Info")) {
            let number =
                |i| Some(u32::from_be_bytes(frame.get(i..i + 4)?.try_into().ok()?) as usize);
            let flags = number(info + 4)?;
            if flags > 15 {
                return None;
            }
            let mut at = info + 8;
            for (bit, n) in [4, 4, 100, 4].into_iter().enumerate() {
                if flags & (1 << bit) == 0 {
                    continue;
                }
                if bit == 0 {
                    declared = Some(number(at)?);
                }
                if bit == 1 && number(at)? != total && number(at)? != total - len {
                    return None;
                }
                at += n;
                if at > len {
                    return None;
                }
            }
            if let Some(tag) = frame.get(at..at + 24)
                && matches!(&tag[..4], b"LAME" | b"Lavc" | b"Lavf")
            {
                let pad = u32::from_be_bytes([0, tag[21], tag[22], tag[23]]);
                samples -= i64::from((pad >> 12) + (pad & 4095));
            }
        } else {
            samples += frames as i64;
        }
        data = &data[len..];
        count += 1;
    }
    if count < 2 || samples <= 0 || declared.is_some_and(|n| n != count && n != count - 1) {
        return None;
    }
    let rate = first?.0 as i64;
    Some((samples * 1000 + rate / 2) / rate)
}

pub(super) fn check_drawing(doc: &Value) -> Result<(), AppError> {
    if doc["version"] != 2
        || doc["engine"] != "excalidraw"
        || doc["revision"].as_i64().is_none_or(|n| n < 1)
        || doc["pageCount"] != 1
    {
        return Err(invalid());
    }
    let snap = &doc["snapshot"];
    let mut count = 0;
    let mut checked = std::collections::HashSet::new();
    for shape in snap["elements"].as_array().ok_or_else(invalid)? {
        if shape.get("isDeleted").is_some_and(|v| !v.is_boolean()) {
            return Err(invalid());
        }
        if shape["isDeleted"] == true {
            continue;
        }
        count += 1;
        match shape["type"].as_str() {
            Some("rectangle" | "ellipse" | "diamond" | "line" | "arrow" | "freedraw" | "text") => {}
            Some("image") => {
                if shape.get("status").is_some_and(|s| s != "saved") {
                    return Err(invalid());
                }
                let file = shape["fileId"].as_str().ok_or_else(invalid)?;
                if !checked.insert(file) {
                    continue;
                }
                let src = snap["files"][file]["dataURL"]
                    .as_str()
                    .and_then(|v| v.strip_prefix("data:image/png;base64,"))
                    .ok_or_else(invalid)?;
                let data = STANDARD.decode(src).map_err(|_| invalid())?;
                if data.len() > 4 << 20 {
                    return Err(invalid());
                }
                dimensions(&data, ImageFormat::Png)?;
            }
            _ => return Err(invalid()),
        }
    }
    if doc["shapeCount"] != count
        || count > 0
            && (doc["previewPath"].as_str().is_none_or(str::is_empty)
                || doc["generationRender"].is_null())
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn stage(
    s: &AppState,
    team: &str,
    input: &[Input],
    items: &mut Vec<Media>,
) -> Result<Vec<StoredObject>, AppError> {
    let mut files = Vec::new();
    for f in input {
        let id = Uuid::new_v4().to_string();
        let stored = s
            .storage
            .put_bytes(team, &id, None, Some(&f.mime), &f.data)
            .await
            .map_err(AppError::internal)?;
        items.push(Media {
            id,
            kind: stored.kind.clone(),
            mime: f.mime.clone(),
            size: stored.size,
            width: f.width,
            height: f.height,
            duration_ms: f.duration_ms,
            has_audio: stored.kind == "audio",
            key: stored.object_key.clone(),
            etag: stored.etag.clone(),
            endpoint: String::new(),
            bucket: String::new(),
            public_url: String::new(),
        });
        if stored.kind == "video" {
            let m = probe::probe_video(&stored.absolute_path)
                .await
                .map_err(|_| invalid())?;
            let format = if f.mime == "video/mp4" { "mp4" } else { "webm" };
            if !m.format_name.split(',').any(|s| s == format)
                || !m.has_video
                || m.width <= 0
                || m.height <= 0
                || !(1..=600_000).contains(&m.duration_ms)
            {
                return Err(invalid());
            }
            let row = items.last_mut().ok_or_else(invalid)?;
            row.width = m.width.into();
            row.height = m.height.into();
            row.duration_ms = m.duration_ms;
            row.has_audio = m.has_audio;
        }
        files.push(stored);
    }
    Ok(files)
}

pub(super) async fn publish(
    s: &AppState,
    team: &str,
    files: &[StoredObject],
    items: &mut [Media],
) -> Result<(), AppError> {
    for (item, file) in items.iter_mut().zip(files) {
        if let Some((endpoint, bucket, key, url)) =
            maybe_offload_to_r2(s.db.data_dir(), &s.storage, team, &item.id, file).await?
        {
            item.endpoint = endpoint;
            item.bucket = bucket;
            item.key = key;
            item.public_url = url;
        }
    }
    Ok(())
}

pub(super) async fn cleanup(s: &AppState, items: &[Media]) {
    for item in items {
        let result = if item.bucket.is_empty() {
            s.storage.delete_object(&item.key).await.is_ok()
        } else {
            match (r2::load_config(s.db.data_dir()), SafeHttpClient::from_env()) {
                (Ok(cfg), Ok(client))
                    if cfg.bucket == item.bucket && cfg.endpoint == item.endpoint =>
                {
                    r2::delete_object(&client, &cfg, &item.key).await.is_ok()
                }
                _ => false,
            }
        };
        if !result {
            tracing::warn!(resource=%item.id,"导入回滚后暂存文件清理失败");
        }
    }
}
