use super::*;
use crate::worker::references::{image_mask, owned};
use base64::{Engine as _, engine::general_purpose::STANDARD};
mod media;

#[derive(Clone, Copy)]
pub(super) struct Reference<'a> {
    pub kind: &'static str,
    pub role: &'static str,
    media: &'a Value,
}
impl Reference<'_> {
    fn id(&self) -> &str {
        field(self.media, "id")
    }
    fn error(&self, index: usize) -> TaskRunError {
        let label = match (self.kind, self.role) {
            (_, "mask") => "蒙版",
            ("video", _) => "参考视频",
            ("audio", _) => "参考音频",
            _ => "参考图片",
        };
        TaskRunError::failed(
            "REQUEST_NOT_SENT",
            &format!("第 {index} 项{label}无法读取或未能确认上传，未发送生成请求"),
        )
    }
}

pub(super) fn ordered<'a>(input: &'a Value, kind: &str) -> Run<Vec<Reference<'a>>> {
    let meta = &input["metadata"];
    if kind == "video" && !field(meta, "videoDraftTaskId").trim().is_empty() {
        return Ok(vec![]);
    }
    let mask = image_mask(input).map_err(|_| before())?;
    let mut refs = vec![];
    for (key, ty) in [
        ("referenceImages", "image"),
        ("referenceVideos", "video"),
        ("referenceAudios", "audio"),
    ] {
        if !input[key].is_null() && !input[key].is_array() {
            return Err(before());
        }
        for media in input[key].as_array().into_iter().flatten() {
            if !media.is_object()
                || kind == "image" && ty != "image"
                || kind == "audio" && ty == "video"
            {
                return Err(before());
            }
            if field(media, "role") == "mask" {
                continue;
            }
            refs.push(Reference {
                kind: ty,
                role: "reference",
                media,
            });
        }
    }
    if let Some(media) = mask {
        if kind != "image" {
            return Err(before());
        }
        refs.push(Reference {
            kind: "image",
            role: "mask",
            media,
        });
    }
    if refs.len() > 128 {
        return Err(before());
    }
    if kind != "video" {
        return Ok(refs);
    }
    let mut ordered = vec![];
    if !meta["videoReferenceOrder"].is_null() {
        for key in meta["videoReferenceOrder"].as_array().ok_or_else(before)? {
            let id = key.as_str().ok_or_else(before)?;
            if !id.is_empty()
                && let Some(index) = refs.iter().position(|r| r.id() == id)
            {
                ordered.push(refs.remove(index));
            }
        }
    }
    ordered.extend(refs);
    let frames = [
        ("videoStartFrameNodeId", "first_frame"),
        ("videoEndFrameNodeId", "last_frame"),
        ("videoMiddleFrameNodeId", "middle_frame"),
    ];
    for (key, _) in frames {
        let selected = field(meta, key);
        if !selected.is_empty()
            && ordered
                .iter()
                .filter(|r| r.kind == "image" && r.id() == selected)
                .count()
                != 1
        {
            return Err(TaskRunError::failed(
                "REQUEST_NOT_SENT",
                "已选择的关键帧不在本次参考素材中",
            ));
        }
    }
    let mut out = vec![];
    for r in ordered {
        let prior = out.len();
        for (key, role) in frames {
            if r.kind == "image" && !r.id().is_empty() && field(meta, key) == r.id() {
                out.push(Reference { role, ..r });
            }
        }
        if out.len() == prior {
            out.push(r);
        }
    }
    Ok(out)
}

async fn resolve(
    c: &Client<'_>,
    db: &Database,
    store: &LocalResourceStore,
    t: &TaskRow,
    r: &Reference<'_>,
    image_limit: usize,
) -> Run<String> {
    let v = r.media;
    let limit = match r.kind {
        "image" => image_limit.min(30 << 20),
        "video" => 200 << 20,
        "audio" => 50 << 20,
        _ => return Err(before()),
    };
    if let Some(row) = owned(db, &t.user_id, v, r.kind)
        .await
        .map_err(|_| before())?
    {
        if row.size > limit as i64 {
            return Err(before());
        }
        let bytes = source(db, store, &row).await.map_err(|_| before())?;
        let etag = row.etag.trim_matches('"');
        let proof = if etag.len() == 64 && etag.bytes().all(|c| c.is_ascii_hexdigit()) {
            etag
        } else {
            ""
        };
        return media::send(c, &row.kind, &row.mime_type, &bytes, proof, limit).await;
    }
    let raw = if field(v, "url").is_empty() {
        field(v, "dataUrl")
    } else {
        field(v, "url")
    };
    let (bytes, mime) = if let Some(inline) = raw.strip_prefix("data:") {
        let (mime, encoded) = inline.split_once(";base64,").ok_or_else(before)?;
        if encoded.len() > limit * 4 / 3 + 4 {
            return Err(before());
        }
        (
            STANDARD.decode(encoded).map_err(|_| before())?,
            mime.to_string(),
        )
    } else {
        let link = c.link(raw)?;
        if r.kind == "image" {
            return Ok(link.to_string());
        }
        let (data, mime) = SafeHttpClient::from_env()
            .and_then(|http| http.for_origin(link.as_str()))
            .map_err(|_| before())?
            .download_bytes_limited(link.as_str(), limit)
            .await
            .map_err(|_| before())?;
        (data, mime.unwrap_or_default())
    };
    media::send(c, r.kind, &mime, &bytes, "", limit).await
}

pub(super) async fn upload(
    c: &Client<'_>,
    db: &Database,
    store: &LocalResourceStore,
    t: &TaskRow,
    refs: &[Reference<'_>],
    image_limit: usize,
) -> Run<Vec<Value>> {
    let mut records = vec![];
    let mut cache = Vec::<(&Value, &str, String)>::new();
    for (idx, r) in refs.iter().enumerate() {
        let link = if let Some((_, _, url)) = cache
            .iter()
            .find(|(item, kind, _)| std::ptr::eq(*item, r.media) && *kind == r.kind)
        {
            url.clone()
        } else {
            let url = resolve(c, db, store, t, r, image_limit)
                .await
                .map_err(|_| r.error(idx + 1))?;
            cache.push((r.media, r.kind, url.clone()));
            url
        };
        records.push(json!({"kind":r.kind,"role":r.role,"url":link}));
    }
    Ok(records)
}
