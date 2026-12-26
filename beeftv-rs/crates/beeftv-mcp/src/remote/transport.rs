use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use beeftv_providers::client::validate_json_keys;
use futures::StreamExt;
use reqwest::{
    Method, RequestBuilder,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use url::Host;

const JSON_LIMIT: usize = 24 << 20;
pub(super) const BUSINESS_LIMIT: usize = 64 << 20;

pub(super) fn literal(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.~".contains(&c))
}

fn endpoint(raw: &str) -> Option<Url> {
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    if raw.contains(['?', '#', '\\', '%', '@'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    if host.is_empty() || !path.split('/').all(literal) || !raw.ends_with("/api") {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let local = match url.host()? {
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
        Host::Domain(host) => host == "localhost",
    };
    if scheme != "https" && !(scheme == "http" && local) {
        return None;
    }
    Some(url)
}

fn failure(code: i64, v: &Value, token: &str) -> Failure {
    let reason = v["reason"].as_str().filter(|v| {
        !v.is_empty()
            && v.len() <= 80
            && !v.contains(token)
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
    });
    let (fallback, msg) = match code {
        401 => ("unauthorized", "客户端凭据已失效"),
        403 => ("permission_denied", "客户端未获授权"),
        404 => ("not_found", "未找到工具或目标对象"),
        409 => ("conflict", "操作已冲突，请核对原回执和版本"),
        429 => ("rate_limited", "请求过于频繁"),
        500.. => ("upstream_error", "服务未完成请求，请核对原操作"),
        _ => ("operation_failed", "请求未通过工作区校验"),
    };
    Failure::new(code, reason.unwrap_or(fallback), msg)
}

impl Remote {
    pub fn new(
        api: &str,
        id: &str,
        secret: String,
        read_only: bool,
        all_business: bool,
    ) -> Result<Self> {
        let base = endpoint(api).ok_or_else(Failure::invalid)?;
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b":_-.".contains(&c))
            || secret.is_empty()
            || secret.len() > 4096
            || !secret.bytes().all(|c| c.is_ascii_graphic())
        {
            return Err(Failure::invalid());
        }
        let mut headers = HeaderMap::new();
        let mut auth =
            HeaderValue::from_str(&format!("Bearer {secret}")).map_err(|_| Failure::invalid())?;
        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);
        headers.insert(
            "x-beeftv-client",
            HeaderValue::from_str(id).map_err(|_| Failure::invalid())?,
        );
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(180))
            .default_headers(headers);
        if base.host_str() == Some("localhost") {
            let port = base.port_or_known_default().ok_or_else(Failure::invalid)?;
            builder = builder.resolve_to_addrs(
                "localhost",
                &[
                    SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                    SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
                ],
            );
        }
        Ok(Self {
            http: builder.build().map_err(|_| Failure::transport())?,
            base,
            secret,
            read_only,
            all_business,
        })
    }

    pub(super) fn path(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        {
            let mut path = url.path_segments_mut().map_err(|_| Failure::invalid())?;
            for segment in segments {
                if matches!(*segment, "" | "." | "..")
                    || segment.trim() != *segment
                    || segment.len() > 1024
                    || segment.contains(['/', '\\', '%', '?', '#'])
                    || segment.chars().any(char::is_control)
                {
                    return Err(Failure::new(400, "invalid_path", "无效的工具路径参数"));
                }
                path.push(segment);
            }
        }
        Ok(url)
    }

    pub(super) async fn discover(&self, path: &[&str]) -> Result<Value> {
        let request = self.http.get(self.path(path)?).timeout(Duration::from_secs(5));
        self.send(request, false).await
    }

    pub(super) async fn invoke(&self, name: &str, id: &str, args: Value) -> Result<Value> {
        let request = self
            .http
            .request(Method::POST, self.path(&["ops", name])?)
            .json(&json!({"opId":id,"params":args}));
        self.send(request, false).await
    }

    /// Reject oversized and non-envelope replies. Neither raw provider errors,
    /// transport URLs nor authorization values belong in the model transcript.
    pub(super) async fn send(&self, req: RequestBuilder, business: bool) -> Result<Value> {
        let response = req.send().await.map_err(|_| Failure::transport())?;
        let status = response.status();
        if status.is_redirection() {
            return Err(Failure::new(502, "redirect_blocked", "已阻止工作区请求重定向"));
        }
        let mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let limit = if business { BUSINESS_LIMIT } else { JSON_LIMIT };
        let too_large = || Failure::new(413, "response_too_large", "工作区响应过大，请缩小查询范围");
        if response.content_length().is_some_and(|n| n > limit as u64) {
            return Err(too_large());
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(part) = stream.next().await {
            let chunk = part.map_err(|_| Failure::transport())?;
            if bytes.len() + chunk.len() > limit {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let error = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(failure(i64::from(status.as_u16()), &error, &self.secret));
        }
        if business
            && (mime.starts_with("image/")
                || mime.starts_with("audio/")
                || mime.starts_with("video/")
                || mime == "application/octet-stream"
                || mime == "application/zip"
                || mime == "text/csv")
        {
            if bytes
                .windows(self.secret.len())
                .any(|window| window == self.secret.as_bytes())
            {
                return Err(Failure::transport());
            }
            return Ok(json!({"mimeType":mime,"data":STANDARD.encode(bytes)}));
        }
        if !validate_json_keys(&bytes) {
            return Err(Failure::transport());
        }
        let mut envelope: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::transport())?;
        let code = envelope["code"].as_i64().ok_or_else(Failure::transport)?;
        if code != 0 {
            return Err(failure(code, &envelope, &self.secret));
        }
        let mut data = envelope.get_mut("data").ok_or_else(Failure::transport)?.take();
        content::redact(&mut data, &self.secret);
        Ok(data)
    }
}
