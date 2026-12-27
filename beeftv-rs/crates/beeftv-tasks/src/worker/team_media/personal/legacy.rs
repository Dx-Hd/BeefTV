//! 官方旧视频和语音传输仅用于明确未声明统一协议的类型，提交后不再切换协议。
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(super) fn speech_payload(t: &TaskRow, input: &Value, model: &str) -> Run<Value> {
    let cfg = &input["config"];
    let format = match field(cfg, "audioFormat") {
        "" => "mp3",
        s => s,
    };
    let mut req = json!({"model":model,"input":t.prompt,"response_format":format,
        "speed":options::number(&cfg["audioSpeed"])?.filter(|v| *v!=0.).unwrap_or(1.)});
    let voice = field(cfg, "audioVoice").trim();
    if input["metadata"]["audioOperation"] == "generate" {
        req["response_format"] = json!("mp3");
        req["metadata"] =
            json!({"audio_setting":{"sample_rate":44100,"bitrate":256000,"format":"mp3"}});
    } else {
        req["voice"] = json!(if voice.is_empty() { "alloy" } else { voice });
    }
    if !field(cfg, "audioInstructions").is_empty() {
        req["instructions"] = cfg["audioInstructions"].clone();
    }
    Ok(req)
}

pub(super) fn video_payload(body: &Value) -> Run<Value> {
    let input = &body["input"];
    let options = &body["options"];
    let mut payload = json!({"model":body["model"]});
    let mut meta = json!({});
    if body["operation"] != "draft_to_final" {
        payload["prompt"] = input["prompt"].clone();
    }
    if !matches!(
        field(body, "operation"),
        "image_to_video" | "reference_to_video" | "text_to_video"
    ) {
        meta["operation"] = body["operation"].clone();
    }
    for (key, v) in options.as_object().ok_or_else(before)? {
        if matches!(
            key.as_str(),
            "watermark" | "generate_audio" | "return_last_frame" | "draft" | "draft_task_id"
        ) {
            meta[key] = v.clone();
        }
        match key.as_str() {
            "seconds" => payload[key] = json!(v.as_f64().ok_or_else(before)?.to_string()),
            "generate_audio" | "watermark" => {}
            _ => payload[key] = v.clone(),
        }
    }
    if meta != json!({}) {
        payload["metadata"] = meta;
    }
    if let Some(refs) = input["references"].as_array() {
        let mut content = vec![];
        for r in refs {
            let name = format!("{}_url", field(r, "kind"));
            let role = if r["role"] == "reference" {
                format!("reference_{}", field(r, "kind"))
            } else {
                field(r, "role").to_string()
            };
            let mut record = json!({"type":name,"role":role});
            record[&name] = json!({"url":r["url"]});
            content.push(record);
        }
        payload["content"] = Value::Array(content);
    }
    Ok(payload)
}

async fn send(
    c: &Client<'_>,
    path: &str,
    body: Option<&Value>,
    key: &str,
) -> Run<reqwest::Response> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {}", c.provider.api_key)).map_err(|_| before())?,
    );
    let verb = if body.is_some() {
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert(
            "idempotency-key",
            HeaderValue::from_str(key).map_err(|_| before())?,
        );
        Method::POST
    } else {
        headers.insert(
            "x-beeftv-video-delivery",
            HeaderValue::from_static("direct"),
        );
        Method::GET
    };
    let res = c
        .api
        .send_json(
            verb,
            &format!("{}{path}", c.provider.base_url),
            headers,
            body.map(|v| v.to_string().into_bytes()),
        )
        .await
        .map_err(|_| if body.is_some() { unknown() } else { pending() })?;
    if body.is_some() && !res.status().is_success() {
        if res.status().is_client_error() && !matches!(res.status().as_u16(), 408 | 409 | 425 | 429)
        {
            return Err(TaskRunError::failed(
                "UPSTREAM_FAILED",
                "官方媒体服务拒绝本次请求",
            ));
        }
        return Err(unknown());
    }
    Ok(res)
}

async fn read(mut res: reqwest::Response, max: usize) -> Run<(Vec<u8>, String)> {
    if !res.status().is_success() {
        return Err(pending());
    }
    let mime = res
        .headers()
        .get("content-type")
        .and_then(|s| s.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mut bytes = vec![];
    while let Some(chunk) = res.chunk().await.map_err(|_| pending())? {
        if bytes.len() + chunk.len() > max {
            return Err(pending());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, mime))
}

async fn response(res: reqwest::Response) -> Run<Value> {
    let (bytes, _) = read(res, 4 << 20).await?;
    if !beeftv_providers::client::validate_json_keys(&bytes) {
        return Err(pending());
    }
    serde_json::from_slice(&bytes).map_err(|_| pending())
}

fn binary(kind: &str, id: &str, bytes: &[u8], mime: &str) -> TaskOutcome {
    TaskOutcome::Media(MediaGenerationResult {
        binary: None,
        provider_request_id: id.into(),
        direct: id.is_empty(),
        outputs: vec![MediaOutput {
            kind: kind.into(),
            url: String::new(),
            mime_type: mime.into(),
            b64_json: STANDARD.encode(bytes),
            width: 0,
            height: 0,
            duration_ms: 0,
        }],
    })
}

async fn events(c: &Client<'_>, data: &[u8]) -> Run<(Vec<u8>, String)> {
    let events = std::str::from_utf8(data)
        .map_err(|_| unknown())?
        .replace("\r\n", "\n");
    let mut done = false;
    let mut bytes = vec![];
    let mut link = String::new();
    for frame in events.split("\n\n") {
        let raw = frame
            .lines()
            .filter_map(|s| s.strip_prefix("data:").map(str::trim))
            .collect::<Vec<_>>()
            .join("\n");
        if raw.is_empty() || raw == "[DONE]" {
            continue;
        }
        if !beeftv_providers::client::validate_json_keys(raw.as_bytes()) {
            return Err(unknown());
        }
        let message: Value = serde_json::from_str(&raw).map_err(|_| unknown())?;
        if !message["error"].is_null() {
            return Err(unknown());
        }
        match field(&message, "type") {
            "speech.audio.delta" if !done => bytes.extend(
                STANDARD
                    .decode(field(&message, "audio"))
                    .map_err(|_| unknown())?,
            ),
            "speech.audio.done" if !done => {
                done = true;
                link = field(&message, "audio_url").to_owned();
            }
            "speech.audio.delta" | "speech.audio.done" | "error" => return Err(unknown()),
            _ => {}
        }
    }
    if !done || bytes.is_empty() == link.is_empty() {
        return Err(unknown());
    }
    if !link.is_empty() {
        let url = c.link(&link).map_err(|_| unknown())?;
        let (data, mime) = SafeHttpClient::from_env()
            .and_then(|h| h.for_origin(url.as_str()))
            .map_err(|_| unknown())?
            .download_bytes_limited(url.as_str(), 64 << 20)
            .await
            .map_err(|_| unknown())?;
        return Ok((data, mime.unwrap_or_default()));
    }
    Ok((bytes, "audio/mpeg".into()))
}

// 老语音接口可能用 HTTP 200 返回 JSON 错误。只有与请求格式相符的字节才能作为音频入库。
fn audio_type<'a>(declared: &'a str, format: &str, data: &[u8]) -> Run<&'a str> {
    let mime = match declared.split(';').next().unwrap_or_default().trim() {
        "" | "application/octet-stream" => match format {
            "mp3" => "audio/mpeg",
            "wav" => "audio/wav",
            "opus" => "audio/opus",
            "aac" => "audio/aac",
            "flac" => "audio/flac",
            "pcm" => "audio/pcm",
            _ => return Err(unknown()),
        },
        value => value,
    };
    let frame = |mask| data.len() >= 2 && data[0] == 0xff && data[1] & mask == mask;
    let ok = match mime {
        "audio/mpeg" | "audio/mp3" => data.starts_with(b"ID3") || frame(0xe0),
        "audio/wav" | "audio/wave" | "audio/x-wav" => {
            data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE")
        }
        "audio/opus" | "audio/ogg" => data.starts_with(b"OggS"),
        "audio/flac" | "audio/x-flac" => data.starts_with(b"fLaC"),
        "audio/aac" => data.starts_with(b"ADIF") || frame(0xf0),
        "audio/pcm" | "audio/l16" => {
            data.iter()
                .any(|b| b.is_ascii_control() && !b.is_ascii_whitespace())
                || std::str::from_utf8(data).is_err()
        }
        _ => false,
    };
    if ok { Ok(mime) } else { Err(unknown()) }
}
pub(super) async fn speech(c: &Client<'_>, t: &TaskRow, payload: &Value) -> Run<TaskOutcome> {
    let res = send(c, "/audio/speech", Some(payload), &t.id).await?;
    let (mut bytes, mut mime) = read(res, 64 << 20).await.map_err(|_| unknown())?;
    if mime == "text/event-stream" {
        (bytes, mime) = events(c, &bytes).await?;
    }
    let ty = audio_type(&mime, field(payload, "response_format"), &bytes)?;
    Ok(binary("audio", "", &bytes, ty))
}

fn find_video(state: &Value, depth: u8) -> Option<&str> {
    if depth > 5 {
        return None;
    }
    for key in ["data", "result", "video", "output", "metadata"] {
        if state[key].is_object()
            && let Some(url) = find_video(&state[key], depth + 1)
        {
            return Some(url);
        }
    }
    ["video_url", "videoUrl", "url", "result_url", "resultUrl"]
        .iter()
        .find_map(|name| state[name].as_str().filter(|v| !v.is_empty()))
}

pub(super) async fn query(c: &Client<'_>, db: &Database, t: &TaskRow, id: &str) -> Run<Value> {
    if !valid_id(id) {
        return Err(pending());
    }
    let mut res = send(c, &format!("/videos/{id}"), None, "").await?;
    if res.status() == 404 {
        res = send(c, &format!("/video/generations/{id}"), None, "").await?;
    }
    let json = response(res).await?;
    let mut state = &json;
    let mut out = json!({"task_ref":id,"media_type":"video","task_id":id});
    loop {
        for key in ["id", "task_id", "taskId"] {
            if !state[key].is_null() && state[key] != "" && state[key] != id {
                return Err(pending());
            }
        }
        for key in ["usage_state", "billing_state", "reconcile_deadline"] {
            if let Some(v) = state.get(key).filter(|v| !v.is_null()) {
                out[key] = v.clone();
            }
        }
        if !state["data"].is_object() {
            break;
        }
        state = &state["data"];
    }
    let mut status = field(&state["metadata"], "generation_status");
    if status.is_empty() {
        status = field(state, "status");
    }
    out["status"] = json!(match status.to_ascii_lowercase().as_str() {
        "succeeded" | "success" | "done" => "completed",
        "failure" | "expired" => "failed",
        rest => rest,
    });
    if let Some(url) = find_video(state, 0) {
        out["url"] = json!(url);
    }
    receipt::record(db, t, id, &mut out, "video", &c.provider.model).await?;
    Ok(out)
}

pub(super) async fn video(
    c: &Client<'_>,
    db: &Database,
    t: &TaskRow,
    payload: Option<&Value>,
    cancel: &mut watch::Receiver<bool>,
) -> Run<TaskOutcome> {
    let id = if let Some(body) = payload {
        let res = send(c, "/videos", Some(body), &t.id).await?;
        let result = response(res).await.map_err(|_| unknown())?;
        let item = if result["data"].is_object() {
            &result["data"]
        } else {
            &result
        };
        let id = if !field(item, "id").is_empty() {
            field(item, "id")
        } else {
            field(item, "task_id")
        };
        if !valid_id(id) {
            return Err(unknown());
        }
        if !repo::set_task_provider_request_id(db.pool(), &t.id, id)
            .await
            .map_err(|_| unknown())?
        {
            return Err(TaskRunError::Cancelled);
        }
        id.to_owned()
    } else {
        t.provider_request_id.clone()
    };
    for _ in 0..300 {
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        let mut v = tokio::select! {
            biased;
            _ = cancel.changed() => return Err(TaskRunError::Cancelled),
            result = query(c, db, t, &id) => result?,
        };
        match receipt::classify(&v) {
            receipt::Status::Ready => {
                let url = field(&v, "url");
                let path = format!("/videos/{id}/content");
                let alt = format!("/video/generations/{id}/content");
                let owned = [&path, &alt].into_iter().find(|p| {
                    url == format!("/v1{p}") || url == format!("{}{p}", c.provider.base_url)
                });
                if url.is_empty() || owned.is_some() {
                    use beeftv_providers::client::{BinaryTransfer, Transfer, download_permit};
                    let route = owned.unwrap_or(&path);
                    let slot = tokio::select! {
                        _=cancel.changed()=>return Err(TaskRunError::Cancelled),
                        slot=download_permit()=>slot,
                    };
                    let res = tokio::select! {
                        biased;
                        _ = cancel.changed() => return Err(TaskRunError::Cancelled),
                        result = send(c, route, None, "") => result?,
                    };
                    if res.content_length().is_some_and(|n| n > 200 << 20) {
                        return Err(pending());
                    }
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        "authorization",
                        HeaderValue::from_str(&format!("Bearer {}", c.provider.api_key))
                            .map_err(|_| pending())?,
                    );
                    headers.insert(
                        "x-beeftv-video-delivery",
                        HeaderValue::from_static("direct"),
                    );
                    let transfer = Transfer {
                        client: c.api.clone(),
                        source: format!("{}{route}", c.provider.base_url),
                        headers,
                        response: res,
                        slot,
                    };
                    let mut result = binary("video", &id, &[], "video/mp4");
                    if let TaskOutcome::Media(media) = &mut result {
                        media.binary = Some(BinaryTransfer::new(transfer));
                    }
                    return Ok(result);
                }
                v["outputs"] = json!([{"kind":"video","url":url}]);
                return receipt::deliver(c, &id, "video", &v);
            }
            receipt::Status::Failed => return Err(receipt::failed(&v)),
            receipt::Status::Unclear => return Err(pending()),
            receipt::Status::Waiting => {}
        }
        tokio::select! {_=cancel.changed()=>return Err(TaskRunError::Cancelled),_=tokio::time::sleep(Duration::from_millis(2500))=>{}}
    }
    Err(pending())
}
