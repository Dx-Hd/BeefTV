//! 助手只读取已授权的团队素材，客户端不能提供媒体地址或任意模型输入。
use super::{
    generation::{digest, id, invalid, stale, strict, string},
    prompts::asset,
};
use crate::{ApiError, AppState, routes_resources::serve_resource};
use axum::{body::to_bytes, http::HeaderMap};
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_core::AppError;
use beeftv_db::{models::TeamMemberRow, repo};
use serde_json::{Value, json};
use std::collections::HashSet;

const LIMIT: usize = 3 * 1024 * 1024;
type Result<T> = std::result::Result<T, ApiError>;

fn wav(bytes: &[u8], item: &Value) -> Option<Vec<u8>> {
    fn word(b: &[u8], i: usize) -> Option<usize> {
        Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize)
    }
    fn short(b: &[u8], i: usize) -> Option<usize> {
        Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize)
    }
    if !bytes.starts_with(b"RIFF")
        || word(bytes, 4)? + 8 != bytes.len()
        || bytes.get(8..12)? != b"WAVE"
    {
        return None;
    }
    let (mut data, mut fmt) = (None, None);
    let mut pos = 12;
    while pos < bytes.len() {
        let len = word(bytes, pos + 4)?;
        let chunk = bytes.get(pos + 8..pos + 8 + len)?;
        match bytes.get(pos..pos + 4)? {
            b"fmt " if fmt.is_none() => fmt = Some(chunk.get(..16)?),
            b"data" if data.is_none() => data = Some(chunk),
            b"data" | b"fmt " => return None,
            _ => {}
        }
        pos += 8 + len + len % 2;
    }
    let data = data?;
    let fmt = fmt?;
    let (channels, rate, width, bits) = (
        short(fmt, 2)?,
        word(fmt, 4)?,
        short(fmt, 12)?,
        short(fmt, 14)?,
    );
    if pos != bytes.len()
        || short(fmt, 0)? != 1
        || !(1..=2).contains(&channels)
        || !(8000..=96000).contains(&rate)
        || !matches!(bits, 8 | 16 | 24 | 32)
        || width != channels * bits / 8
        || word(fmt, 8)? != rate * width
        || !data.len().is_multiple_of(width)
    {
        return None;
    }
    let frames = data.len() / width;
    let duration = frames as f64 / rate as f64;
    let start = if item["start"].is_null() {
        0.
    } else {
        item["start"].as_f64()?
    };
    let end = if item["end"].is_null() && item["start"].is_null() {
        duration
    } else {
        item["end"].as_f64()?
    };
    if start < 0. || end <= start || end > duration + 0.05 {
        return None;
    }
    let first = (start * rate as f64).floor() as usize;
    let last = ((end * rate as f64).ceil() as usize).min(frames);
    if last <= first || last - first > rate * 15 {
        return None;
    }
    let data = &data[first * width..last * width];
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&((data.len() + 36 + data.len() % 2) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt \x10\0\0\0");
    out.extend_from_slice(fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 != 0 {
        out.push(0);
    }
    Some(out)
}

fn matches_resource(v: &Value, resource: &str) -> bool {
    let tag = format!("resource:{resource}");
    v["storageKey"] == tag || v["resourceId"] == resource
}

pub(super) async fn verify(
    s: &AppState,
    m: &TeamMemberRow,
    doc: &Value,
    body: &Value,
) -> Result<(String, Vec<Value>)> {
    let node = |key: &str| {
        doc["nodes"]
            .as_array()
            .and_then(|nodes| nodes.iter().find(|n| n["id"] == key))
            .ok_or_else(|| AppError::forbidden("所选节点不属于当前画布"))
    };
    for selected in body["selectedNodeIds"].as_array().ok_or_else(invalid)? {
        node(id(selected, 80)?)?;
    }
    let mut approved = HashSet::new();
    let mut total = 0usize;
    let mut media = vec![];
    let mut proofs = vec![];
    for a in body["attachments"].as_array().ok_or_else(invalid)? {
        strict(
            a,
            &[
                "resourceId",
                "kind",
                "name",
                "mimeType",
                "bytes",
                "purpose",
                "start",
                "end",
                "durationMs",
                "nodeId",
                "assetId",
            ],
        )?;
        let rid = id(&a["resourceId"], 128)?;
        let kind = id(&a["kind"], 8)?;
        let purpose = string(&a["purpose"]);
        if string(&a["name"]).len() > 512
            || !matches!(
                (kind, purpose),
                (
                    "image",
                    "analysis" | "character" | "scene" | "style" | "first-frame" | "last-frame"
                ) | ("audio", "analysis" | "rhythm" | "sound")
            )
        {
            return Err(invalid().into());
        }
        let has_node = !string(&a["nodeId"]).is_empty();
        let has_asset = !string(&a["assetId"]).is_empty();
        if !has_node && !has_asset {
            return Err(invalid().into());
        }
        if has_node && !matches_resource(&node(id(&a["nodeId"], 80)?)?["metadata"], rid) {
            return Err(stale().into());
        }
        if has_asset {
            let key = id(&a["assetId"], 80)?;
            let item = asset(s, &m.team_id, key).await?;
            if !matches_resource(&item["data"], rid) {
                return Err(stale().into());
            }
            approved.insert(key);
        }
        let resource = repo::get_resource(s.db.pool(), &m.team_id, rid)
            .await?
            .filter(|r| r.kind == kind && r.status == "ready" && r.size > 0)
            .ok_or_else(|| AppError::forbidden("所选团队素材不可用"))?;
        if resource.size as usize > LIMIT - total {
            return Err(AppError::bad_request("单轮素材总大小不能超过 3 MB").into());
        }
        let scoped = AppState {
            workspace_id: m.team_id.clone(),
            ..s.clone()
        };
        let response = serve_resource(&scoped, rid, &HeaderMap::new(), true)
            .await
            .map_err(|_| stale())?;
        if !response.status().is_success() {
            return Err(stale().into());
        }
        let data = to_bytes(response.into_body(), LIMIT - total)
            .await
            .map_err(|_| stale())?;
        if data.len() != resource.size as usize {
            return Err(stale().into());
        }
        total += data.len();
        if kind == "image" {
            if !a["start"].is_null() || !a["end"].is_null() {
                return Err(invalid().into());
            }
            let format = image::guess_format(&data).map_err(|_| invalid())?;
            let mime = match format {
                image::ImageFormat::Jpeg => "image/jpeg",
                image::ImageFormat::Png => "image/png",
                _ => return Err(invalid().into()),
            };
            if mime != resource.mime_type {
                return Err(stale().into());
            }
            let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(&data), format)
                .into_dimensions()
                .map_err(|_| invalid())?;
            if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 50_000_000 {
                return Err(invalid().into());
            }
            media.push(json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{}",STANDARD.encode(&data)),"mimeType":mime}}));
        } else {
            if !matches!(
                resource.mime_type.as_str(),
                "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave"
            ) {
                return Err(invalid().into());
            }
            let audio = wav(&data, a).ok_or_else(|| {
                AppError::bad_request("请选择不超过 15 秒的 PCM WAV 音频或有效片段")
            })?;
            media.push(json!({"type":"input_audio","input_audio":{"format":"wav","data":STANDARD.encode(audio)}}));
        }
    }
    for reference in body["references"].as_array().ok_or_else(invalid)? {
        strict(reference, &["kind", "id"])?;
        let key = id(&reference["id"], 80)?;
        if reference["kind"] != "asset"
            || (!approved.contains(key)
                && !string(&body["message"]).contains(&format!("@[asset:{key}]")))
        {
            return Err(invalid().into());
        }
        let a = asset(s, &m.team_id, key).await?;
        proofs.push(a["versionProof"].clone());
    }
    let hash = digest(&json!([proofs, media]));
    Ok((hash, media))
}
