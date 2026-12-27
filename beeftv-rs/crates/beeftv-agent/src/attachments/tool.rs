//! 只接收已授权媒体工具生成的原始结果。工具记录保留事实和源时间，二进制只进入本轮媒体块。
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

const PART: usize = 8 << 20;
fn invalid() -> AppError {
    AppError::bad_request("媒体工具返回的来源、片段或内容校验失败")
}

fn source(v: &Value) -> Result<Value> {
    let required = |key: &str| v[key].as_str().ok_or_else(invalid);
    let canvas = checks::id(required("canvasId")?)?;
    let resource = checks::id(required("resourceId")?)?;
    let node = v["nodeId"].as_str().unwrap_or_default();
    let asset = v["assetId"].as_str().unwrap_or_default();
    if node.is_empty() == asset.is_empty() {
        return Err(invalid());
    }
    checks::id(if node.is_empty() { asset } else { node })?;
    let version = required("version")?;
    let start = v["startMs"].as_i64().ok_or_else(invalid)?;
    let end = v["endMs"].as_i64().ok_or_else(invalid)?;
    if start < 0
        || end < start
        || version.len() != 64
        || !version.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    let mut out = json!({"canvasId":canvas,"resourceId":resource,"nodeId":node,"assetId":asset,
        "version":version,"startMs":start,"endMs":end});
    if matches!(
        v["timestampKind"].as_str(),
        Some("sample" | "requested_seek")
    ) {
        out["timestampKind"] = v["timestampKind"].clone()
    }
    Ok(out)
}

// FFmpeg 输出管道中的 RIFF/data 长度可以是 0xffffffff。仅保留已核实的单声道 PCM，去除元数据。
pub fn canonical_wav(bytes: &[u8]) -> Result<Vec<u8>> {
    let size = |n: usize| {
        bytes
            .get(n..n + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or_else(invalid)
    };
    if !bytes.starts_with(b"RIFF")
        || bytes.get(8..12) != Some(b"WAVE")
        || (size(4)? != u32::MAX && size(4)? as usize + 8 != bytes.len())
    {
        return Err(invalid());
    }
    let mut rate = None;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let tag = &bytes[pos..pos + 4];
        let n = size(pos + 4)?;
        pos += 8;
        let length = if n == u32::MAX && tag == b"data" {
            bytes.len() - pos
        } else {
            n as usize
        };
        if length > bytes.len() - pos {
            return Err(invalid());
        }
        let chunk = &bytes[pos..pos + length];
        match tag {
            b"fmt "
                if rate.is_none()
                    && length >= 16
                    && chunk[..4] == [1, 0, 1, 0]
                    && chunk[12..16] == [2, 0, 16, 0] =>
            {
                let hz = size(pos + 4)?;
                if !matches!(hz, 16_000 | 24_000) || size(pos + 8)? != hz * 2 {
                    return Err(invalid());
                }
                rate = Some(hz);
            }
            b"data" if pos + length == bytes.len() => {
                return media::wav(chunk.to_vec(), rate.ok_or_else(invalid)?);
            }
            b"fmt " | b"data" => return Err(invalid()),
            _ => {}
        }
        pos += length + (length % 2);
    }
    Err(invalid())
}

fn decoded(mime: &str, data: &str, hash: &str) -> Result<Vec<u8>> {
    if data.is_empty() || data.len() > PART.div_ceil(3) * 4 {
        return Err(invalid());
    }
    let raw = STANDARD.decode(data).map_err(|_| invalid())?;
    if raw.len() > PART || format!("{:x}", Sha256::digest(&raw)) != hash {
        return Err(invalid());
    }
    match mime {
        "image/png" | "image/jpeg" => {
            let image = image::ImageReader::new(std::io::Cursor::new(&raw))
                .with_guessed_format()
                .map_err(|_| invalid())?;
            if image.format().map(|f| f.to_mime_type()) != Some(mime) {
                return Err(invalid());
            }
            let (w, h) = image.into_dimensions().map_err(|_| invalid())?;
            if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32 << 20 {
                return Err(invalid());
            }
        }
        "video/mp4" if raw.get(4..8) == Some(b"ftyp") && raw.windows(4).any(|s| s == b"mdat") => {}
        "audio/wav" => return canonical_wav(&raw),
        _ => return Err(invalid()),
    }
    Ok(raw)
}

impl Prepared {
    pub fn absorb_tool(&mut self, tool_id: &str, result: &mut Value) -> Result<()> {
        if !matches!(
            tool_id,
            "media.inspect" | "media_inspect" | "media.overview" | "media_overview"
        ) {
            return Ok(());
        }
        let mut content = result
            .get_mut("content")
            .map(Value::take)
            .ok_or_else(invalid)?;
        let parts = content
            .as_array_mut()
            .filter(|values| values.len() <= 16)
            .ok_or_else(invalid)?;
        let origin = source(&result["source"])?;
        let mut safe = Self {
            canvas: origin["canvasId"].as_str().map(str::to_owned),
            ..Default::default()
        };
        let mut evidence = vec![];
        let mut total = 0;
        for part in parts {
            let child = source(&part["source"])?;
            if ["canvasId", "resourceId", "nodeId", "assetId", "version"]
                .iter()
                .any(|k| child[*k] != origin[*k])
            {
                return Err(invalid());
            }
            let span = |v: &Value, k: &str| v[k].as_i64().unwrap_or_default();
            let (start, end) = (span(&child, "startMs"), span(&child, "endMs"));
            let kind = part["type"].as_str().ok_or_else(invalid)?;
            let mime = part["mimeType"].as_str().ok_or_else(invalid)?;
            let hash = part["sha256"].as_str().ok_or_else(invalid)?;
            if start < span(&origin, "startMs")
                || end > span(&origin, "endMs")
                || !matches!(
                    (kind, mime),
                    ("image", "image/png" | "image/jpeg")
                        | ("audio", "audio/wav")
                        | ("video", "video/mp4")
                        | ("media", "audio/wav" | "video/mp4")
                )
                || (kind == "image" && start != end)
                || (kind != "image" && !(1..=15_000).contains(&(end - start)))
            {
                return Err(invalid());
            }
            let bytes = decoded(mime, part["data"].as_str().ok_or_else(invalid)?, hash)?;
            total += bytes.len();
            if total > PART {
                return Err(invalid());
            }
            let summary = json!({"type":kind,"mimeType":mime,"sha256":hash,"source":child});
            safe.text(format!("媒体工具 {tool_id} 的只读素材及源时间：{summary}"))?;
            safe.media(mime, &bytes)?;
            evidence.push(summary);
        }
        self.extend(safe)?;
        result["source"] = origin;
        result["content"] = Value::Array(evidence);
        Ok(())
    }
}
