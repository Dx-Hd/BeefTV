//! 官方媒体共用受管提交、轮询与上传。个人超分单独绑定账号和报价。
mod artifact;
mod upscale;
use super::*;
pub(crate) use artifact::finish_upscale;
pub use artifact::inspect_upscale;
use beeftv_core::AppError;
use beeftv_db::models::ResourceRow;
use beeftv_media::r2;
use beeftv_providers::plugin_runtime::MediaOutput;
use reqwest::{
    Method, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use sha2::{Digest, Sha256};
pub(crate) use upscale::download_legacy;
pub use upscale::{
    UPSCALE, bind_upscale, estimate_upscale, is_personal_upscale, upscale_target_matches,
    validate_upscale_recovery,
};

pub async fn source(
    db: &Database,
    store: &LocalResourceStore,
    r: &ResourceRow,
) -> Result<Vec<u8>, AppError> {
    let error = || AppError::conflict("引用资源不可用或已变化");
    let max = match r.kind.as_str() {
        "image" => 30 << 20,
        "video" => 200 << 20,
        "audio" => 50 << 20,
        _ => return Err(error()),
    };
    if r.size < 1 || r.size > max || r.status != "ready" {
        return Err(error());
    }
    let bytes = if r.provider == "s3" {
        let cfg = r2::load_config(db.data_dir()).map_err(|_| error())?;
        if !cfg.enabled
            || r.bucket != cfg.bucket
            || r.endpoint.trim_end_matches('/') != cfg.endpoint.trim_end_matches('/')
        {
            return Err(error());
        }
        let url = r2::resolve_read_url(&cfg, &r.object_key).map_err(|_| error())?;
        SafeHttpClient::from_env()
            .and_then(|c| c.for_origin(&url))
            .map_err(|_| error())?
            .download_bytes_limited(&url, r.size as usize)
            .await
            .map_err(|_| error())?
            .0
    } else {
        let (mut file, size) = store.open_file(&r.object_key).await.map_err(|_| error())?;
        if size != r.size as u64 {
            return Err(error());
        }
        let mut bytes = vec![0u8; size as usize];
        tokio::io::AsyncReadExt::read_exact(&mut file, &mut bytes)
            .await
            .map_err(|_| error())?;
        bytes
    };
    if bytes.len() != r.size as usize {
        return Err(error());
    }
    Ok(bytes)
}

type Run<T> = Result<T, TaskRunError>;
fn before() -> TaskRunError {
    TaskRunError::failed(
        "REQUEST_NOT_SENT",
        "官方媒体能力或引用素材已变化，未发送生成请求",
    )
}
fn pending() -> TaskRunError {
    TaskRunError::failed("PROVIDER_POLL_PENDING", "原任务待核对，请稍后取回结果")
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
const PROTOCOL: &str = "managed-media-v1";
const HEADER: &str = "x-beefapi-media-protocol";

struct Client<'a> {
    provider: &'a ResolvedTaskProvider,
    api: SafeHttpClient,
}
impl<'a> Client<'a> {
    fn new(provider: &'a ResolvedTaskProvider) -> Run<Self> {
        let api = SafeHttpClient::from_env()
            .and_then(|c| c.for_origin(&provider.base_url))
            .map_err(|_| before())?;
        Ok(Self { provider, api })
    }
    async fn request(&self, path: &str, payload: Option<&Value>) -> Run<Value> {
        self.request_with_key(path, payload, None).await
    }
    async fn request_with_key(
        &self,
        path: &str,
        payload: Option<&Value>,
        key: Option<&str>,
    ) -> Run<Value> {
        let url = format!("{}{path}", self.provider.base_url.trim_end_matches('/'));
        let mut headers = HeaderMap::new();
        if !path.starts_with("/media-upscale/") {
            headers.insert(HEADER, HeaderValue::from_static(PROTOCOL));
        }
        headers.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {}", self.provider.api_key))
                .map_err(|_| before())?,
        );
        let method = if let Some(body) = payload {
            headers.insert("content-type", HeaderValue::from_static("application/json"));
            if let Some(id) = key.or_else(|| body["task_ref"].as_str()) {
                headers.insert(
                    "idempotency-key",
                    HeaderValue::from_str(id).map_err(|_| before())?,
                );
            }
            Method::POST
        } else {
            Method::GET
        };
        let mut response = self
            .api
            .send_json(
                method,
                &url,
                headers,
                payload.map(|v| v.to_string().into_bytes()),
            )
            .await
            .map_err(|_| pending())?;
        if !response.status().is_success() {
            if matches!(path, "/media/tasks" | "/media-upscale/tasks")
                && matches!(
                    response.status().as_u16(),
                    400 | 401 | 403 | 413 | 415 | 422
                )
            {
                return Err(TaskRunError::failed(
                    "UPSTREAM_FAILED",
                    "官方媒体服务拒绝本次生成",
                ));
            }
            return Err(pending());
        }
        if path == "/models" && response.headers().get(HEADER).is_none_or(|v| v != PROTOCOL) {
            return Err(before());
        }
        let mut data = vec![];
        while let Some(chunk) = response.chunk().await.map_err(|_| pending())? {
            if data.len() + chunk.len() > 4 << 20 {
                return Err(pending());
            }
            data.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&data).map_err(|_| pending())
    }
    fn link(&self, raw: &str) -> Run<Url> {
        let url = Url::parse(raw).map_err(|_| before())?;
        let origin = Url::parse(&self.provider.base_url).map_err(|_| before())?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || (url.scheme() != "https" && url.origin() != origin.origin())
        {
            return Err(before());
        }
        Ok(url)
    }
    async fn put(&self, part: &Value, data: &[u8]) -> Run<()> {
        let url = self.link(field(part, "upload_url"))?;
        let mut headers = HeaderMap::new();
        if let Some(required) = part["required_headers"].as_object() {
            for (k, v) in required {
                let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| before())?;
                if matches!(
                    name.as_str(),
                    "authorization"
                        | "cookie"
                        | "host"
                        | "transfer-encoding"
                        | "proxy-authorization"
                ) {
                    return Err(before());
                }
                if name == "content-length" {
                    continue;
                }
                headers.insert(
                    name,
                    HeaderValue::from_str(v.as_str().ok_or_else(before)?).map_err(|_| before())?,
                );
            }
        }
        let http = SafeHttpClient::from_env()
            .and_then(|c| c.for_origin(url.as_str()))
            .map_err(|_| before())?;
        let res = http
            .put_object(&url, headers, data.to_vec().into())
            .await
            .map_err(|_| before())?;
        if !res.status().is_success() {
            return Err(before());
        }
        Ok(())
    }
    async fn upload(&self, r: &ResourceRow, data: &[u8], proof: &str) -> Run<String> {
        let sha = format!("{:x}", Sha256::digest(data));
        if !proof.is_empty() && proof != sha {
            return Err(before());
        }
        let req = json!({"resumable":true,"kind":r.kind,"bytes":data.len(),"sha256":sha,"mime":r.mime_type});
        let session = self.request("/media/uploads", Some(&req)).await?;
        let ticket = field(&session, "ticket");
        if ticket.is_empty() || !matches!(field(&session, "upload_method"), "" | "PUT") {
            return Err(before());
        }
        if let Some(parts) = session["multipart"]["parts"].as_array() {
            let mut offset = 0usize;
            for (i, part) in parts.iter().enumerate() {
                let count = part["bytes"]
                    .as_u64()
                    .filter(|&n| n > 0 && n <= data.len() as u64)
                    .ok_or_else(before)? as usize;
                if part["number"] != i + 1 || offset + count > data.len() {
                    return Err(before());
                }
                if part["received"] != true {
                    self.put(part, &data[offset..offset + count]).await?
                }
                offset += count;
            }
            if offset != data.len() {
                return Err(before());
            }
        } else {
            self.put(&session, data).await?
        }
        let confirmed = self
            .request("/media/uploads/complete", Some(&json!({"ticket":ticket})))
            .await?;
        if confirmed["kind"] != r.kind
            || confirmed["sha256"] != sha
            || confirmed["bytes"] != data.len()
        {
            return Err(before());
        }
        Ok(self.link(field(&confirmed, "url"))?.to_string())
    }

    async fn supports(&self, mode: &str) -> Run<bool> {
        let discovery = self.request("/models", None).await?;
        let spec = &discovery["media_protocol"];
        if spec["version"] != PROTOCOL
            || spec["task_submit_url"] != "/v1/media/tasks"
            || spec["task_query_url_template"] != "/v1/media/tasks/{task_ref}"
            || spec["uploads_url"] != "/v1/media/uploads"
        {
            return Err(before());
        }
        let types = spec["supported_media_types"]
            .as_array()
            .ok_or_else(before)?;
        if types.is_empty() || types.iter().any(|v| !v.is_string()) {
            return Err(before());
        }
        Ok(types.iter().any(|v| v == mode))
    }

    async fn prepare(
        &self,
        db: &Database,
        store: &LocalResourceStore,
        t: &TaskRow,
        input: &Value,
        kind: &str,
    ) -> Run<Value> {
        let mode = mode(t, kind);
        if !is_personal_upscale(t) && !self.supports(mode).await? {
            return Err(before());
        }
        let mut sources = vec![];
        if mode == "upscale" {
            sources.push((
                kind,
                field(&input["upscale"], "resourceId"),
                "source",
                field(&input["upscale"], "sha256"),
            ));
        } else {
            for item in input["orderedReferences"].as_array().ok_or_else(before)? {
                let id = field(item, "storageKey")
                    .strip_prefix("resource:")
                    .ok_or_else(before)?;
                sources.push((
                    field(item, "kind"),
                    id,
                    field(item, "role"),
                    field(item, "sha256"),
                ));
            }
        }
        let (operation, options) = options(mode, kind, input, !sources.is_empty())?;
        let mut references = vec![];
        for (ty, id, role, proof) in sources {
            let r = repo::get_resource(db.pool(), &t.user_id, id)
                .await
                .map_err(|_| before())?
                .filter(|r| r.kind == ty && r.mime_type.starts_with(&format!("{ty}/")))
                .ok_or_else(before)?;
            let data = source(db, store, &r).await.map_err(|_| before())?;
            let url = self.upload(&r, &data, proof).await?;
            references.push(json!({"kind":ty,"role":role,"url":url}));
        }
        if is_personal_upscale(t) && upscale::legacy(t, input)? {
            return upscale::legacy_payload(
                &self.provider.model,
                kind,
                input,
                field(&references[0], "url"),
            );
        }
        let mut request = json!({"task_ref":t.id,"model":self.provider.model,"media_type":mode,"operation":operation,
            "input":{"prompt":t.prompt},"options":options});
        if is_personal_upscale(t) {
            request["input"] = json!({});
        }
        if !references.is_empty() {
            request["input"]["references"] = json!(references)
        }
        Ok(request)
    }
}

fn mode<'a>(task: &TaskRow, kind: &'a str) -> &'a str {
    if task.task_type == "team_upscale" || is_personal_upscale(task) {
        "upscale"
    } else {
        kind
    }
}
fn options<'a>(mode: &str, kind: &str, input: &'a Value, has_refs: bool) -> Run<(&'a str, Value)> {
    let extra = &input["extra"];
    let text = |k| field(extra, k);
    let mut opts = json!({});
    let op = match mode {
        "upscale" => {
            opts["upscale_factor"] = input["upscale"]["scale"].clone();
            if kind == "image" {
                opts["output_format"] = input["upscale"]["format"].clone();
                opts["face_enhancement"] = json!(false)
            } else {
                opts["H264_output"] = json!(true)
            }
            "upscale"
        }
        "image" => {
            opts = json!({"size":extra["size"],"quality":extra["quality"],"n":1});
            if extra["transparentBackground"] == true {
                opts["background"] = json!("transparent");
                opts["output_format"] = json!("png")
            }
            if has_refs { "edit" } else { "generate" }
        }
        "audio" => {
            if !matches!(text("audioVoice"), "auto" | "") {
                opts["voice"] = extra["audioVoice"].clone()
            }
            if !text("audioInstructions").is_empty() {
                opts["instructions"] = extra["audioInstructions"].clone()
            }
            for (k, name, baseline) in [
                ("audioPitch", "pitch", 0.0),
                ("audioVolume", "volume", 1.0),
                ("audioSpeed", "speed", 1.0),
            ] {
                if let Ok(v) = text(k).parse::<f64>()
                    && v != baseline
                {
                    opts[name] = json!(v)
                }
            }
            if !matches!(text("audioFormat"), "" | "mp3") {
                opts["response_format"] = extra["audioFormat"].clone()
            }
            "synthesize"
        }
        "video" => {
            opts = json!({"seconds":text("seconds").parse::<f64>().map_err(|_|before())?,
                "aspect_ratio":extra["size"],"resolution":extra["vquality"],"generate_audio":extra["generateAudio"]});
            if extra["watermark"].is_boolean() {
                opts["watermark"] = extra["watermark"].clone()
            }
            if let Some(v) = extra.get("middleFrameTime") {
                opts["middle_frame_time"] = v.clone();
            }
            match text("videoFrameOperation") {
                "" if has_refs => "reference_to_video",
                "" => "text_to_video",
                op => op,
            }
        }
        _ => return Err(before()),
    };
    Ok((op, opts))
}

fn valid_receipt(t: &TaskRow, receipt: &Value, kind: &str) -> bool {
    receipt["task_ref"] == t.id
        && receipt["media_type"] == mode(t, kind)
        && (!is_personal_upscale(t) || receipt.get("model").is_none_or(|v| v == &t.model))
}
pub(super) async fn observe(
    provider: &ResolvedTaskProvider,
    task: &TaskRow,
    kind: &str,
) -> repo::CancellationObservation {
    use repo::CancellationObservation::*;
    let Ok(c) = Client::new(provider) else {
        return Unavailable;
    };
    if is_personal_upscale(task) {
        let Ok(input) = serde_json::from_str(&task.input_json) else {
            return Unavailable;
        };
        match upscale::legacy(task, &input) {
            Ok(true) => return upscale::observe_legacy(&c, task, kind).await,
            Err(_) => return Unavailable,
            Ok(false) => {}
        }
    }
    if task.provider_request_id != task.id {
        return Unavailable;
    }
    let Ok(v) = c.request(&format!("/media/tasks/{}", task.id), None).await else {
        return Unavailable;
    };
    if !valid_receipt(task, &v, kind) {
        return Unavailable;
    }
    match field(&v, "status") {
        "cancelled" | "canceled" => Confirmed,
        "completed" => Completed,
        "failed" if v["billing_state"] == "refunded" => Confirmed,
        "failed" => Failed,
        _ => Running,
    }
}

pub(super) async fn run(
    db: &Database,
    store: &LocalResourceStore,
    task: &TaskRow,
    provider: &ResolvedTaskProvider,
    kind: &str,
    input: &Value,
    cancel: &mut watch::Receiver<bool>,
) -> Run<TaskOutcome> {
    let c = Client::new(provider)?;
    let legacy = is_personal_upscale(task) && upscale::legacy(task, input)?;
    let mut first = None;
    if task.provider_request_id.is_empty() {
        let payload = tokio::select! {
            _=cancel.changed()=>return Err(TaskRunError::Cancelled),
            v=c.prepare(db,store,task,input,kind)=>v.map_err(|_|before())?,
        };
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        if legacy {
            let id = upscale::submit_legacy(&c, db, task, &payload).await?;
            return upscale::poll_legacy(&c, &id, kind, cancel).await;
        }
        // 固定任务号先落盘。即使 POST 途中断电，恢复也只能查询该编号。
        match repo::set_task_provider_request_id(db.pool(), &task.id, &task.id).await {
            Ok(true) => {}
            Ok(false) => return Err(TaskRunError::Cancelled),
            Err(_) => return Err(before()),
        }
        first = Some(c.request("/media/tasks", Some(&payload)).await?);
    } else if legacy {
        return upscale::poll_legacy(&c, &task.provider_request_id, kind, cancel).await;
    } else if task.provider_request_id != task.id {
        return Err(pending());
    }
    for _ in 0..300 {
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        let v = match first.take() {
            Some(v) => v,
            None => {
                c.request(&format!("/media/tasks/{}", task.id), None)
                    .await?
            }
        };
        if !valid_receipt(task, &v, kind) {
            return Err(pending());
        }
        match field(&v, "status") {
            "completed" => {
                if matches!(
                    field(&v, "billing_state"),
                    "precharged" | "reserved" | "pending"
                ) {
                    return Err(pending());
                }
                let outputs = v["outputs"]
                    .as_array()
                    .filter(|a| a.len() == 1)
                    .ok_or_else(pending)?;
                let out = &outputs[0];
                if out["kind"] != kind {
                    return Err(pending());
                }
                let url = c.link(field(out, "url")).map_err(|_| pending())?;
                let output = MediaOutput {
                    url: url.to_string(),
                    kind: kind.into(),
                    b64_json: String::new(),
                    mime_type: String::new(),
                    width: 0,
                    height: 0,
                    duration_ms: 0,
                };
                return Ok(TaskOutcome::Media(MediaGenerationResult {
                    direct: false,
                    provider_request_id: task.id.clone(),
                    outputs: vec![output],
                }));
            }
            "failed" | "cancelled" | "canceled"
                if matches!(field(&v, "billing_state"), "refunded" | "not_charged" | "") =>
            {
                return Err(TaskRunError::failed(
                    "UPSTREAM_FAILED",
                    "官方媒体服务确认生成失败或已取消",
                ));
            }
            "failed" | "cancelled" | "canceled" => return Err(pending()),
            _ => {}
        }
        tokio::select! {_=cancel.changed()=>return Err(TaskRunError::Cancelled),_=tokio::time::sleep(Duration::from_secs(3))=>{}}
    }
    Err(pending())
}
