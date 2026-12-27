use super::*;
use axum::body::to_bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_db::{models::ResourceRow, repo};
use beeftv_providers::client::{SafeHttpClient, validate_json_keys};
use std::{io::Cursor, time::Duration};

const MAX_IMAGE: i64 = 64 << 20;
const MAX_RESPONSE: usize = 4 << 20;

pub(super) struct Source {
    pub resource: ResourceRow,
    pub sha: String,
    mime: &'static str,
    pixels: i64,
    bytes: Bytes,
}

fn dimensions(bytes: &[u8]) -> Option<(&'static str, i64)> {
    use image::{ImageFormat, ImageReader};
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let (mime, (w, h)) = match reader.format()? {
        ImageFormat::Png => ("image/png", reader.into_dimensions().ok()?),
        ImageFormat::Jpeg => ("image/jpeg", reader.into_dimensions().ok()?),
        ImageFormat::WebP => ("image/webp", reader.into_dimensions().ok()?),
        ImageFormat::Gif
            if bytes.len() >= 13 && (bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a")) =>
        {
            let width = u16::from_le_bytes([bytes[6], bytes[7]]);
            let height = u16::from_le_bytes([bytes[8], bytes[9]]);
            ("image/gif", (u32::from(width), u32::from(height)))
        }
        _ => return None,
    };
    ((1..=32768).contains(&w) && (1..=32768).contains(&h)).then_some((mime, i64::from(w) * i64::from(h)))
}

pub(super) async fn source(s: &AppState, actor: &Actor, id: &str) -> Result<Source, ApiError> {
    let resource = repo::get_resource(s.db.pool(), &actor.team, id)
        .await?
        .ok_or(art::Error::Changed)?;
    if resource.kind != "image"
        || resource.status != "ready"
        || !(1..=MAX_IMAGE).contains(&resource.size)
        || !matches!(resource.provider.as_str(), "local" | "s3")
    {
        return Err(art::Error::Mode.into());
    }
    let scoped = AppState {
        workspace_id: actor.team.clone(),
        ..s.clone()
    };
    let resp = crate::routes_resources::serve_resource(&scoped, id, &HeaderMap::new(), true)
        .await
        .map_err(|e| {
            if e.0.status >= 500 {
                ApiError(AppError::new(502, "批改原图暂时无法读取"))
            } else {
                art::Error::Changed.into()
            }
        })?;
    if !resp.status().is_success() {
        return Err(art::Error::Changed.into());
    }
    let bytes = to_bytes(resp.into_body(), resource.size as usize)
        .await
        .map_err(|_| art::Error::Changed)?;
    if bytes.len() as i64 != resource.size {
        return Err(art::Error::Changed.into());
    }
    let (mime, pixels) = dimensions(&bytes).ok_or(art::Error::Mode)?;
    let sha = art::digest(&bytes);
    Ok(Source {
        resource,
        sha,
        mime,
        pixels,
        bytes,
    })
}

pub(super) struct Wire {
    pub frozen: art::Prepared,
    body: Vec<u8>,
    url: String,
    headers: HeaderMap,
}

pub(super) async fn prepare(s: &AppState, actor: &Actor, r: &Request) -> Result<Wire, ApiError> {
    r.validate()?;
    let model = models::catalog(s)
        .await?
        .remove(&r.model_key)
        .ok_or(art::Error::Mode)?;
    let rate = &model.rows[r.index()?];
    let row = repo::get_canvas_project(s.db.pool(), &actor.team, &r.canvas_id)
        .await?
        .ok_or(art::Error::Missing)?;
    if row.revision != r.canvas_revision {
        return Err(art::Error::Changed.into());
    }
    let doc = serde_json::from_str(&row.payload_json).map_err(|_| art::Error::Changed)?;
    let (id, _) = art::source(&doc, &r.node_id, &r.source_node_id)?;
    let image = source(s, actor, &id).await?;
    if rate["maxImageBytes"].as_i64() < Some(image.resource.size)
        || rate["maxImagePixels"].as_i64() < Some(image.pixels)
        || rate["maxOutputTokens"].as_i64() < Some(r.max_output_tokens)
    {
        return Err(art::Error::Mode.into());
    }
    let mut data_url = String::with_capacity(image.bytes.len().div_ceil(3) * 4 + 32);
    data_url.push_str(&format!("data:{};base64,", image.mime));
    STANDARD.encode_string(&image.bytes, &mut data_url);
    drop(image.bytes);
    let length = data_url.len();
    let mut value = json!({"model":model.id,"stream":false,"n":1,"max_tokens":r.max_output_tokens,
        "messages":[{"role":"system","content":r.system},{"role":"user","content":[
            {"type":"text","text":r.text},{"type":"image_url","image_url":{}}]}],
        "tools":[r.tool],"tool_choice":{"type":"function","function":{"name":r.stage}}});
    value["messages"][1]["content"][1]["image_url"]["url"] = Value::String(data_url);
    let mut body = Vec::with_capacity(length + r.system.len() + r.text.len() + 4096);
    serde_json::to_writer(&mut body, &value).map_err(AppError::internal)?;
    let request_bytes = (body.len() - length) as i64;
    if rate["maxRequestBytes"].as_i64() < Some(request_bytes) {
        return Err(art::Error::Mode.into());
    }
    let mut frozen = art::Prepared {
        quote: Quote {
            operation_id: r.operation_id.clone(),
            canvas_id: r.canvas_id.clone(),
            canvas_revision: r.canvas_revision,
            node_id: r.node_id.clone(),
            source_node_id: r.source_node_id.clone(),
            resource_id: id,
            content_sha256: image.sha,
            config_revision: model.config_rev,
            confirmation: String::new(),
            pricing: art::Price {
                rate_revision: model.rate_rev,
                stage: r.stage.clone(),
                model_key: r.model_key.clone(),
                points: rate["pointsPerCall"].as_i64().ok_or(art::Error::Mode)?,
            },
        },
        api_cost: rate["apiCostMicros"].as_i64().ok_or(art::Error::Mode)?,
        request_sha256: art::digest(&body),
        target_sha256: art::digest(&model.url),
        headers_sha256: model.digest_headers(),
        request_bytes,
        image_bytes: image.resource.size,
        image_pixels: image.pixels,
        object_key: image.resource.object_key,
        etag: image.resource.etag,
    };
    frozen.quote.confirmation = frozen.confirmation(actor)?;
    Ok(Wire {
        frozen,
        body,
        url: model.url,
        headers: model.headers,
    })
}

fn decode(raw: &[u8]) -> Option<Value> {
    if !validate_json_keys(raw) {
        return None;
    }
    let response: Value = serde_json::from_slice(raw).ok()?;
    let [choice] = response["choices"].as_array()?.as_slice() else {
        return None;
    };
    let msg = &choice["message"];
    let content = match &msg["content"] {
        Value::Null => "",
        Value::String(s) => s.as_str(),
        _ => return None,
    };
    let calls = match &msg["tool_calls"] {
        Value::Null => &[][..],
        v => v.as_array()?.as_slice(),
    };
    let (calls, raw) = match (choice["finish_reason"].as_str()?, calls) {
        ("stop", []) => (json!([]), content),
        ("tool_calls", [call]) => {
            let f = &call["function"];
            let args = f["arguments"].as_str()?;
            (
                json!([{"id":call["id"],"type":call["type"],"function":{"name":f["name"],"arguments":args}}]),
                args,
            )
        }
        _ => return None,
    };
    validate_json_keys(raw.as_bytes()).then(|| json!({"content":content,"toolCalls":calls}))
}

impl Wire {
    async fn response(self) -> Option<Value> {
        let client = SafeHttpClient::from_env().ok()?.for_origin(&self.url).ok()?;
        let key = self
            .headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?
            .to_owned();
        let mut response = client
            .send_json(reqwest::Method::POST, &self.url, self.headers, Some(self.body))
            .await
            .ok()?;
        if !response.status().is_success()
            || response.content_length().is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > MAX_RESPONSE {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let value = decode(&bytes)?;
        if key.len() >= 8 && value.to_string().contains(&key) {
            return None;
        }
        Some(value)
    }

    pub async fn dispatch(self, s: &AppState, a: &Actor, r: &Request) -> Result<Value, ApiError> {
        let Some(token) = art::claim(s.db.pool(), a, r, &self.frozen).await? else {
            return art::lookup(s.db.pool(), a, r, None)
                .await?
                .ok_or_else(|| art::Error::Review.into());
        };
        // Finish a claimed request even if the browser navigates away. The token
        // remains a durable barrier if this process is killed instead.
        let db = s.db.clone();
        let team = a.team.clone();
        Ok(beeftv_tasks::diagnostics::child(async move {
            let request = tokio::time::timeout(Duration::from_secs(180), self.response());
            let outcome = match repo::get_task(db.pool(), &team, &token.task_id).await {
                Ok(Some(task)) => beeftv_tasks::diagnostics::task(&db, &task, request).await,
                _ => request.await,
            }.ok().flatten();
            art::finish(db.pool(), token, outcome).await
        })
        .await
        .map_err(AppError::internal)??)
    }
}
