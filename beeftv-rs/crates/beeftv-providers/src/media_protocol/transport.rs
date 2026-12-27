//! 只有创建任务会产生计费。先完整组装并校验请求，再单独处理一次性的发送与回执。
use super::{
    MAX_BINARY_MEDIA_BYTES, MediaGenerateRequest, MediaProtocolError as Error, PluginHttpPayload,
    PluginHttpRequest, ProtocolPlugin, ProviderClientError, SafeHttpClient,
    resolve_file_part_bytes,
};
use crate::{
    channelurl,
    evidence::{self, Attempt, Kind},
    outbound::same_origin,
    plugin_v2::{V2AuthSpec, apply_v2_auth, apply_v2_request_signing},
};
use reqwest::{
    Method, Response, Url,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
    multipart::{Form, Part},
};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Create,
    Query,
    Cancel,
    Result,
}

struct Credentials<'a> {
    auth: Option<&'a V2AuthSpec>,
    api: &'a str,
    secret: &'a str,
    extra: &'a [(String, String)],
}
impl Credentials<'_> {
    fn headers(
        &self,
        spec: Option<&PluginHttpRequest>,
    ) -> Result<(HeaderMap, Vec<(String, String)>), Error> {
        let mut auth = BTreeMap::new();
        let mut query = Vec::new();
        apply_v2_auth(self.auth, self.api, self.secret, &mut auth, &mut query)?;
        let mut headers = HeaderMap::new();
        let multipart = spec.is_some_and(|s| s.multipart);
        if spec.is_some() && !multipart {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        for (key, value) in auth
            .iter()
            .chain(spec.into_iter().flat_map(|s| s.headers.iter()))
        {
            if multipart && key.eq_ignore_ascii_case("content-type") {
                continue;
            }
            let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| Error::NotSubmitted)?;
            let v = HeaderValue::from_str(value).map_err(|_| Error::NotSubmitted)?;
            headers.insert(name, v);
        }
        for (key, value) in self.extra {
            let lower = key.trim().to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "proxy-authorization"
            ) {
                continue;
            }
            if multipart && lower == "content-type" {
                continue;
            }
            if spec.is_none()
                && matches!(
                    lower.as_str(),
                    "range" | "if-range" | "accept-encoding" | "content-type"
                )
            {
                continue;
            }
            let name =
                HeaderName::from_bytes(key.trim().as_bytes()).map_err(|_| Error::NotSubmitted)?;
            let v = HeaderValue::from_str(value.trim()).map_err(|_| Error::NotSubmitted)?;
            headers.entry(name).or_insert(v);
        }
        Ok((headers, query))
    }
    fn sign(
        &self,
        method: &str,
        endpoint: &str,
        headers: &mut HeaderMap,
        payload: &[u8],
    ) -> Result<(), Error> {
        apply_v2_request_signing(
            self.auth,
            self.api,
            self.secret,
            method,
            endpoint,
            headers,
            payload,
        )?;
        Ok(())
    }
}

/// 产物地址不能改变授权目标。只构造同源下载头，不把 API Key 追加到产物的 URL。
pub fn artifact_headers(
    plugin: &ProtocolPlugin,
    base: &str,
    api: &str,
    secret: &str,
    extra: &[(String, String)],
    artifact: &str,
) -> Result<HeaderMap, Error> {
    let origin = Url::parse(base).map_err(|_| Error::NotSubmitted)?;
    let target = Url::parse(artifact).map_err(|_| Error::NotSubmitted)?;
    if !same_origin(&origin, &target)
        || !target.username().is_empty()
        || target.password().is_some()
    {
        return Ok(HeaderMap::new());
    }
    let credentials = Credentials {
        auth: plugin.auth_spec(),
        api,
        secret,
        extra,
    };
    let (mut headers, _) = credentials.headers(None)?;
    credentials.sign("GET", artifact, &mut headers, &[])?;
    Ok(headers)
}

enum Payload {
    Json(Option<Vec<u8>>),
    Multipart(Form),
}
struct Request {
    endpoint: String,
    method: Method,
    headers: HeaderMap,
    payload: Payload,
}
impl Request {
    async fn prepare(
        client: &SafeHttpClient,
        req: &MediaGenerateRequest,
        plugin: &ProtocolPlugin,
        spec: &PluginHttpRequest,
    ) -> Result<Self, Error> {
        let auth = Credentials {
            auth: plugin.auth_spec(),
            api: &req.api_key,
            secret: &req.secret_key,
            extra: &req.extra_headers,
        };
        let (mut headers, query) = auth.headers(Some(spec))?;
        let mut endpoint = channelurl::join(&req.base_url, &spec.path, "/v1");
        if !query.is_empty() {
            let mut url = Url::parse(&endpoint).map_err(|_| Error::NotSubmitted)?;
            url.query_pairs_mut().extend_pairs(query);
            endpoint = url.into();
        }
        let method = Method::from_bytes(spec.method.trim().to_ascii_uppercase().as_bytes())
            .map_err(|_| Error::NotSubmitted)?;
        let payload = if spec.multipart {
            let mut form = Form::new();
            if let Some(Value::Object(map)) = &spec.body {
                for (key, value) in map {
                    let text = match value {
                        Value::Null => continue,
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    form = form.text(key.clone(), text);
                }
            }
            for item in &spec.files {
                let (bytes, mime) =
                    resolve_file_part_bytes(client, &item.source, &item.mime_type).await?;
                let filename = if item.filename.trim().is_empty() {
                    "upload.bin"
                } else {
                    item.filename.trim()
                };
                let part = Part::bytes(bytes)
                    .file_name(filename.to_owned())
                    .mime_str(&mime)
                    .map_err(|_| Error::NotSubmitted)?;
                form = form.part(item.field_name.clone(), part);
            }
            Payload::Multipart(form)
        } else {
            let data = spec
                .body
                .as_ref()
                .filter(|v| !v.is_null())
                .map(serde_json::to_vec)
                .transpose()
                .map_err(|_| Error::NotSubmitted)?;
            auth.sign(
                method.as_str(),
                &endpoint,
                &mut headers,
                data.as_deref().unwrap_or_default(),
            )?;
            Payload::Json(data)
        };
        Ok(Self {
            endpoint,
            method,
            headers,
            payload,
        })
    }
    async fn send(self, client: &SafeHttpClient, stage: Stage) -> Result<Response, Error> {
        if stage == Stage::Create {
            let url = Url::parse(&self.endpoint).map_err(|_| Error::NotSubmitted)?;
            let attempt = Attempt::start(&self.method, &url, &self.headers);
            let mut sent = false;
            return attempt
                .send(async {
                    let request = client
                        .generation_request(self.method, url, self.headers)
                        .await?;
                    let request = match self.payload {
                        Payload::Json(Some(data)) => request.body(data),
                        Payload::Json(None) => request,
                        Payload::Multipart(form) => request.multipart(form),
                    };
                    sent = true;
                    Ok(request.send().await?)
                })
                .await
                .map_err(|e| match e {
                    ProviderClientError::Http(e) if sent && !e.is_builder() && !e.is_connect() => {
                        Error::ReceiptUnavailable
                    }
                    _ => Error::NotSubmitted,
                });
        }
        Ok(match self.payload {
            Payload::Json(body) => {
                client
                    .send_json(self.method, &self.endpoint, self.headers, body)
                    .await?
            }
            Payload::Multipart(form) => {
                client
                    .send_multipart(self.method, &self.endpoint, self.headers, form)
                    .await?
            }
        })
    }
}

fn moderation(doc: &Value) -> bool {
    ["/error/code", "/code", "/data/error/code", "/error/type"]
        .iter()
        .any(|p| {
            doc.pointer(p).and_then(Value::as_str).is_some_and(|value| {
                let code = value.trim().to_ascii_lowercase();
                matches!(
                    code.as_str(),
                    "content_policy_violation" | "content_moderation"
                ) || code.starts_with("safety.input.")
            })
        })
}

async fn read(mut response: Response, limit: usize) -> Result<Vec<u8>, Error> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(ProviderClientError::PayloadTooLarge.into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| ProviderClientError::Http(e.without_url()))?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(ProviderClientError::PayloadTooLarge.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) async fn send_plugin_request(
    client: &SafeHttpClient,
    plugin: &ProtocolPlugin,
    req: &MediaGenerateRequest,
    spec: &PluginHttpRequest,
    stage: Stage,
) -> Result<PluginHttpPayload, Error> {
    let request = Request::prepare(client, req, plugin, spec)
        .await
        .map_err(|err| {
            if stage == Stage::Create {
                Error::NotSubmitted
            } else {
                err
            }
        })?;
    let kind = match stage {
        Stage::Create => Kind::Create,
        Stage::Query => Kind::Poll,
        Stage::Cancel => Kind::Cancel,
        Stage::Result => Kind::Download,
    };
    evidence::capture(kind, exchange(request, client, plugin, stage)).await
}

async fn exchange(
    request: Request,
    client: &SafeHttpClient,
    plugin: &ProtocolPlugin,
    stage: Stage,
) -> Result<PluginHttpPayload, Error> {
    let stream = if client.stream_results
        && stage == Stage::Result
        && request.method == Method::GET
        && matches!(request.payload, Payload::Json(None))
    {
        Some((
            request.endpoint.clone(),
            request.headers.clone(),
            crate::client::download_permit().await,
        ))
    } else {
        None
    };
    let response = request.send(client, stage).await?;
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        // 超时、冲突和网关中断不能证明没有受理，不据此允许重复计费。
        if stage == Stage::Create && matches!(code,400..=406|410|411|413..=415|422|429) {
            let input_rejected = read(response, 64 * 1024)
                .await
                .ok()
                .and_then(|body| serde_json::from_slice(&body).ok())
                .is_some_and(|doc| {
                    evidence::metadata(&doc);
                    moderation(&doc)
                });
            return Err(Error::Rejected {
                status: code,
                input_rejected,
            });
        }
        return Err(ProviderClientError::UpstreamStatus {
            status: code,
            message: "上游接口未返回成功状态".into(),
        }
        .into());
    }
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_ascii_lowercase();
    let binary =
        stage == Stage::Result || (stage == Stage::Create && plugin.expects_binary_payload());
    if binary && mime != "application/json" && !mime.ends_with("+json") {
        if let Some((source, headers, slot)) = stream {
            let transfer = crate::client::Transfer {
                client: client.clone(),
                source,
                headers,
                response,
                slot,
            };
            return Ok(PluginHttpPayload::Binary {
                bytes: Vec::new(),
                mime_type: mime,
                transfer: Some(crate::client::BinaryTransfer::new(transfer)),
            });
        }
        return Ok(PluginHttpPayload::Binary {
            bytes: read(response, MAX_BINARY_MEDIA_BYTES).await?,
            mime_type: mime,
            transfer: None,
        });
    }
    let bytes = read(response, MAX_BINARY_MEDIA_BYTES).await?;
    let doc: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ProviderClientError::Parse("上游响应无法按 JSON 读取".into()))?;
    evidence::metadata(&doc);
    if stage == Stage::Create && doc["error"].is_object() && moderation(&doc) {
        return Err(Error::Rejected {
            status: status.as_u16(),
            input_rejected: true,
        });
    }
    Ok(PluginHttpPayload::Json(doc))
}
