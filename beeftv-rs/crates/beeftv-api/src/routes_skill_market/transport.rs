//! 受信任的市场站点由后端配置；即使服务端返回绝对下载地址，也只能访问站点的 API 前缀。
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use beeftv_providers::client::{SafeHttpClient, validate_json_keys};
use reqwest::{
    Method, Response as Upstream,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, USER_AGENT},
};
use ring::signature::{ED25519, UnparsedPublicKey};
use std::{collections::BTreeMap, env};
use url::Url;

const DEFAULT: &str = "https://beeftv.app/api/beeftv/skillhub/v1";
const MAX_JSON: usize = 2 << 20;
pub(super) struct Market {
    base: Url,
    client: SafeHttpClient,
}
pub(super) fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "btvpub_",
        "private key-----",
        "authorization: bearer ",
        "api_key=",
        "api-key: ",
        "github_pat_",
        "ghp_",
        "aws_secret_access_key",
        "x-goog-api-key",
        "\"devicecode\"",
        "\"accesstoken\"",
        "\"refreshtoken\"",
    ]
    .iter()
    .any(|key| lower.contains(key))
}
fn error_message(status: u16, data: &Value, retry: Option<HeaderValue>, token: &str) -> Failure {
    let reason = data["reason"]
        .as_str()
        .or_else(|| data["error"]["code"].as_str())
        .filter(|r| {
            !r.is_empty()
                && r.len() <= 80
                && !sensitive(r)
                && (token.is_empty() || !r.contains(token))
                && r.bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
        })
        .unwrap_or("market_request_failed");
    let status = if (400..600).contains(&status) {
        status
    } else {
        502
    };
    let message = match status {
        401 => "请先连接技能投稿账号",
        403 => "当前账号没有此技能市场权限",
        404 => "技能市场未找到对应记录",
        409 => "市场内容已更新，请刷新后重新确认",
        429 => "请求过于频繁，请稍后再试",
        _ => "技能市场请求未完成，请检查输入或稍后重试",
    };
    let mut failure = err(status, reason, message);
    failure.retry = retry;
    failure
}
pub(super) async fn limited(mut response: Upstream, limit: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(integrity());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > limit {
            return Err(integrity());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
async fn decoded(response: Upstream, token: &str, authorization: bool) -> Result<Value> {
    let status = response.status();
    let retry = response
        .headers()
        .get(header::RETRY_AFTER)
        .filter(|h| {
            h.to_str().is_ok_and(|v| {
                v.parse::<u32>().is_ok() || chrono::DateTime::parse_from_rfc2822(v).is_ok()
            })
        })
        .cloned();
    let body = limited(response, MAX_JSON).await?;
    let unreadable = || err(502, "market_unreadable", "技能市场返回内容无法读取");
    if !validate_json_keys(&body) {
        return Err(unreadable());
    }
    let mut data: Value = serde_json::from_slice(&body).map_err(|_| unreadable())?;
    if !status.is_success() || data["success"] != true {
        return Err(error_message(status.as_u16(), &data, retry, token));
    }
    if !token.is_empty() && data.to_string().contains(token) {
        return Err(integrity());
    }
    let result = data["data"].take();
    if !authorization && sensitive(&result.to_string()) {
        return Err(integrity());
    }
    Ok(result)
}

impl Market {
    pub(super) fn new(base: &str) -> Result<Self> {
        let base =
            Url::parse(&format!("{}/", base.trim_end_matches('/'))).map_err(|_| unavailable())?;
        let local = base.scheme() == "http"
            && matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if !(local || base.scheme() == "https")
            || !base.has_host()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(unavailable());
        }
        let client = SafeHttpClient::from_env()
            .and_then(|c| c.for_origin(base.as_str()))
            .map_err(|_| unavailable())?;
        Ok(Self { base, client })
    }
    pub(super) fn configured() -> Result<Self> {
        let base = env::var("BEEFTV_SKILLHUB_URL").unwrap_or_default();
        Self::new(if base.trim().is_empty() {
            DEFAULT
        } else {
            base.trim()
        })
    }
    pub(super) fn base(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }
    pub(super) fn fingerprint(&self) -> String {
        digest(self.base())
    }
    pub(super) fn website(&self) -> String {
        format!("{}/skills", self.base.origin().ascii_serialization())
    }
    pub(super) fn site_link(&self, value: &str) -> bool {
        Url::parse(value).is_ok_and(|url| {
            url.origin() == self.base.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && !url.query_pairs().any(|(k, _)| {
                    matches!(
                        k.to_ascii_lowercase().as_str(),
                        "access_token" | "token" | "device_code" | "devicecode" | "key"
                    )
                })
        })
    }
    pub(super) fn url(&self, route: &str) -> Result<Url> {
        let clean = route
            .split('?')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if route.trim().is_empty()
            || route.starts_with("//")
            || clean.contains(['\\', '#'])
            || clean.contains("..")
            || ["%2e", "%2f", "%5c", "%25"]
                .iter()
                .any(|v| clean.contains(v))
        {
            return Err(integrity());
        }
        let route = if route.starts_with(self.base.path()) {
            route
        } else {
            route.trim_start_matches('/')
        };
        let url = self.base.join(route).map_err(|_| integrity())?;
        if self.base.origin() != url.origin()
            || !url.path().starts_with(self.base.path())
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(integrity());
        }
        Ok(url)
    }
    fn headers(&self, token: &str, key: &str) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("BeefTV-SkillHub"));
        if !token.is_empty() {
            let mut auth =
                HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| unavailable())?;
            auth.set_sensitive(true);
            headers.insert(AUTHORIZATION, auth);
        }
        if !key.is_empty() {
            headers.insert(
                "idempotency-key",
                HeaderValue::from_str(key).map_err(|_| invalid())?,
            );
        }
        Ok(headers)
    }
    pub(super) async fn request(
        &self,
        method: Method,
        url: Url,
        token: &str,
        key: &str,
        payload: Option<Value>,
    ) -> Result<Value> {
        let authorization = url.path().ends_with("/authorizations")
            || url.path().ends_with("/authorizations/token");
        let mut headers = self.headers(token, key)?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let body = payload.map(|d| d.to_string().into_bytes());
        tokio::time::timeout(Duration::from_secs(45), async {
            let res = self
                .client
                .send_json(method, url.as_str(), headers, body)
                .await
                .map_err(|_| unavailable())?;
            decoded(res, token, authorization).await
        })
        .await
        .map_err(|_| unavailable())?
    }
    pub(super) async fn get(&self, path: &str, token: &str) -> Result<Value> {
        self.request(Method::GET, self.url(path)?, token, "", None)
            .await
    }
    pub(super) async fn post(
        &self,
        path: &str,
        token: &str,
        key: &str,
        data: Value,
    ) -> Result<Value> {
        self.request(Method::POST, self.url(path)?, token, key, Some(data))
            .await
    }
    pub(super) async fn upload(
        &self,
        path: &str,
        token: &str,
        revision: u64,
        archive: Vec<u8>,
    ) -> Result<Value> {
        let url = self.url(path)?;
        let file = reqwest::multipart::Part::bytes(archive).file_name("skill.zip");
        let form = reqwest::multipart::Form::new()
            .part("file", file)
            .text("revision", revision.to_string());
        tokio::time::timeout(Duration::from_secs(45), async {
            let res = self
                .client
                .send_multipart(Method::POST, url.as_str(), self.headers(token, "")?, form)
                .await
                .map_err(|_| unavailable())?;
            decoded(res, token, false).await
        })
        .await
        .map_err(|_| unavailable())?
    }
    pub(super) async fn stream(&self, url: Url, token: &str, limit: u64) -> Result<Upstream> {
        let res = self
            .client
            .send_json(Method::GET, url.as_str(), self.headers(token, "")?, None)
            .await
            .map_err(|_| unavailable())?;
        if res.status() != 200 {
            decoded(res, token, false).await?;
            return Err(integrity());
        }
        if res.content_length().is_some_and(|n| n > limit) {
            return Err(integrity());
        }
        Ok(res)
    }
    pub(super) async fn archive(&self, path: &str, token: &str) -> Result<Vec<u8>> {
        let limit = context::package::MAX_ARCHIVE;
        tokio::time::timeout(Duration::from_secs(45), async {
            let stream = self.stream(self.url(path)?, token, limit).await?;
            limited(stream, limit as usize).await
        })
        .await
        .map_err(|_| unavailable())?
    }
}

pub(super) fn verify(release: &Value) -> Result<()> {
    let raw = env::var("BEEFTV_SKILLHUB_TRUSTED_KEYS").unwrap_or_default();
    if raw.is_empty() && env::var("BEEFTV_SKILLHUB_REQUIRE_SIGNATURE").as_deref() != Ok("true") {
        return Ok(());
    }
    let keys: BTreeMap<String, String> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
    verify_pinned(release, &keys)
}

pub(super) fn verify_pinned(release: &Value, keys: &BTreeMap<String, String>) -> Result<()> {
    let att = &release["attestation"];
    if att["algorithm"] != "Ed25519" {
        return Err(integrity());
    }
    let key = keys
        .get(att["keyId"].as_str().ok_or_else(integrity)?)
        .ok_or_else(integrity)?;
    let decode = |raw: &str| STANDARD.decode(raw).map_err(|_| integrity());
    let payload = decode(att["payload"].as_str().ok_or_else(integrity)?)?;
    let signature = decode(att["signature"].as_str().ok_or_else(integrity)?)?;
    UnparsedPublicKey::new(&ED25519, decode(key)?)
        .verify(&payload, &signature)
        .map_err(|_| integrity())?;
    if !beeftv_providers::client::validate_json_keys(&payload) {
        return Err(integrity());
    }
    let mut signed: Value = serde_json::from_slice(&payload).map_err(|_| integrity())?;
    let mut actual = release.clone();
    if !signed["attestation"].is_null() {
        return Err(integrity());
    }
    for item in [&mut actual, &mut signed] {
        let map = item.as_object_mut().ok_or_else(integrity)?;
        map.remove("attestation");
        map.remove("compatibility");
    }
    if actual != signed {
        return Err(integrity());
    }
    Ok(())
}
