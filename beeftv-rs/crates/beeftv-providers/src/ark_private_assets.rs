//! 可信素材控制面。请求只绑定方舟的区域端点，与模型调用的认证和费用结算分离。
use crate::{
    client::{SafeHttpClient, validate_json_keys},
    cloud_sign::sign_volcengine_v4,
    outbound::OutboundPolicy,
};
use chrono::Utc;
use reqwest::{
    Method,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

#[derive(Default, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub enabled: bool,
    pub region: String,
    pub project_name: String,
    pub access_key_id: String,
    pub access_key_secret: String,
    pub default_group_id: String,
}

pub fn video(protocol: &str, base: &str) -> bool {
    match protocol.trim() {
        "volcengine-ark-image" | "volcengine-ark-agent-plan-image" => false,
        "volcengine-ark-video" | "volcengine-ark-agent-plan-video" => true,
        _ => Url::parse(base).is_ok_and(|u| {
            let path = u.path().to_ascii_lowercase();
            path.trim_end_matches('/') == "/api/plan/v3" || path.starts_with("/api/plan/v3/")
        }),
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 192
        && !id.contains("..")
        && id
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_' | b'.'))
}

fn loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
}
fn clean(url: &Url) -> bool {
    url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

pub fn normalize_region(input: &str) -> Option<String> {
    let region = input.trim().to_ascii_lowercase();
    if region.is_empty()
        || region.len() > 60
        || region.starts_with('-')
        || region.ends_with('-')
        || !region
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return None;
    }
    Some(if region == "ap-southeast" {
        "ap-southeast-1".into()
    } else {
        region
    })
}

pub struct Endpoint {
    region: String,
    api: Url,
    isolated: bool,
}
impl Endpoint {
    pub fn configured(region: &str) -> Option<Self> {
        let region = normalize_region(region)?;
        let suffix = if region.starts_with("ap-") {
            "byteplusapi.com"
        } else {
            "volcengineapi.com"
        };
        let default = format!("https://ark.{region}.{suffix}/");
        let test_url = std::env::var("CANVAS_ARK_PRIVATE_ASSET_API_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let api = Url::parse(test_url.as_deref().unwrap_or(&default)).ok()?;
        if !clean(&api) || (test_url.is_some() && (!loopback(&api) || api.scheme() != "http")) {
            return None;
        }
        Some(Self {
            api,
            region,
            isolated: test_url.is_some(),
        })
    }
    pub fn identity(&self) -> &str {
        self.api.as_str()
    }
    pub fn accepts_model(&self, base: &str) -> bool {
        let Ok(target) = Url::parse(base) else {
            return false;
        };
        if !clean(&target) {
            return false;
        }
        if self.isolated {
            return target.origin() == self.api.origin();
        }
        let host = target.host_str().unwrap_or_default();
        target.scheme() == "https"
            && target.port().is_none()
            && (host == format!("ark.{}.volces.com", self.region)
                || (self.region.starts_with("ap-")
                    && (host == format!("ark.{}.bytepluses.com", self.region)
                        || format!("ark.{}.bytepluses.com", self.region.trim_end_matches("-1"))
                            == host)))
    }
    pub fn source_url(&self, resource: &str, token: &str) -> Option<String> {
        if !valid_id(resource) {
            return None;
        }
        let mut base = Url::parse(&std::env::var("CANVAS_PUBLIC_BASE_URL").ok()?).ok()?;
        if !self.accepts_storage(base.as_str()) {
            return None;
        }
        base.path_segments_mut().ok()?.pop_if_empty().extend([
            "api",
            "resources",
            resource,
            "ark-source",
        ]);
        base.query_pairs_mut().append_pair("ticket", token);
        Some(base.into())
    }
    pub fn accepts_storage(&self, base: &str) -> bool {
        let Ok(url) = Url::parse(base) else {
            return false;
        };
        if !clean(&url) {
            return false;
        }
        if self.isolated {
            return loopback(&url) && matches!(url.scheme(), "http" | "https");
        }
        url.scheme() == "https" && !loopback(&url)
    }
}

#[derive(Debug)]
pub enum Review {
    Pending,
    Active,
    Rejected(String),
}
#[derive(Debug)]
pub struct Failure {
    pub message: String,
    /// 请求是否可能已经被受理。不确定时不得重新创建素材。
    pub uncertain: bool,
    unsupported_moderation: bool,
}
impl Failure {
    fn new(message: &str, uncertain: bool) -> Self {
        Self {
            message: message.into(),
            uncertain,
            unsupported_moderation: false,
        }
    }
    fn transport() -> Self {
        Self::new("方舟素材服务未返回可核对的回执", true)
    }
}
pub struct Control<'a> {
    pub settings: &'a Settings,
    pub endpoint: &'a Endpoint,
}

fn field(value: &Value, keys: &[&str]) -> String {
    for root in [
        value,
        &value["Result"],
        &value["Asset"],
        &value["Group"],
        &value["Data"],
    ] {
        for v in [root, &root["Asset"], &root["Group"], &root["Data"]] {
            for k in keys {
                if let Some(s) = v[*k].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    return s.into();
                }
                if let Some(i) = v[*k].as_u64() {
                    return i.to_string();
                }
            }
        }
    }
    String::new()
}

impl Control<'_> {
    fn safe(&self, s: &str, default: &str) -> String {
        let lower = s.to_lowercase();
        if s.trim().is_empty()
            || s.contains(&self.settings.access_key_id)
            || s.contains(&self.settings.access_key_secret)
            || s.contains(['/', '\\', '?', '@', '&', '='])
            || s.chars().any(char::is_control)
            || [
                "secret",
                "password",
                "signature",
                "authorization",
                "token",
                "cookie",
                "bearer",
                "accesskey",
                "api_key",
                "sk-",
                "ticket",
                "resource:",
                "data:",
            ]
            .iter()
            .any(|v| lower.contains(v))
            || s.split_whitespace().any(|s| s.len() > 40 && s.is_ascii())
        {
            return default.to_owned();
        }
        s.chars().take(160).collect()
    }
    async fn call(&self, action: &str, payload: Value) -> Result<Value, Failure> {
        use crate::evidence::{Kind, capture};
        let kind = if action == "GetAsset" {
            Kind::Poll
        } else {
            Kind::Create
        };
        capture(kind, self.exchange(action, payload)).await
    }
    async fn exchange(&self, action: &str, payload: Value) -> Result<Value, Failure> {
        let cfg = self.settings;
        let mut url = self.endpoint.api.clone();
        url.query_pairs_mut()
            .append_pair("Action", action)
            .append_pair("Version", "2024-01-01");
        let body =
            serde_json::to_vec(&payload).map_err(|_| Failure::new("方舟素材参数无效", false))?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        sign_volcengine_v4(
            "POST",
            &url,
            &mut headers,
            &body,
            &cfg.access_key_id,
            &cfg.access_key_secret,
            "ark",
            &self.endpoint.region,
            Utc::now(),
        )
        .map_err(|_| Failure::new("方舟素材库鉴权配置有误", false))?;
        let client = SafeHttpClient::new(OutboundPolicy {
            allow_private_upstreams: self.endpoint.isolated,
            allowed_private_hosts: vec![],
        })
        .and_then(|c| c.for_origin(url.as_str()))
        .map_err(|_| Failure::new("素材服务地址不可用", false))?;
        let (status, raw) = tokio::time::timeout(Duration::from_secs(20), async {
            let mut res = client
                .send_json(Method::POST, url.as_str(), headers, Some(body))
                .await
                .map_err(|_| Failure::transport())?;
            let mut bytes = Vec::new();
            while let Some(chunk) = res.chunk().await.map_err(|_| Failure::transport())? {
                if bytes.len().saturating_add(chunk.len()) > 1 << 20 {
                    return Err(Failure::transport());
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok((res.status(), bytes))
        })
        .await
        .map_err(|_| Failure::transport())??;
        if !validate_json_keys(&raw) {
            return Err(Failure::transport());
        }
        let response: Value = serde_json::from_slice(&raw).map_err(|_| Failure::transport())?;
        crate::evidence::metadata(&response);
        let error = &response["ResponseMetadata"]["Error"];
        if !status.is_success() || !error.is_null() {
            let code = error["Code"].as_str().unwrap_or_default();
            let msg = error["Message"].as_str().unwrap_or_default();
            let detail = format!("{code} {msg}").trim().to_owned();
            let lower = detail.to_lowercase();
            let uncertain = status.is_server_error()
                || (status.is_success() && !field(&response, &["AssetId", "Id", "ID"]).is_empty());
            let unsupported_moderation = !uncertain
                && lower.contains("moderation")
                && [
                    "invalidparameter",
                    "unknownparameter",
                    "unsupported",
                    "unrecognized",
                    "not support",
                ]
                .iter()
                .any(|s| lower.contains(s));
            let reason = self.safe(&detail, "方舟素材库请求被拒绝");
            return Err(Failure {
                message: format!("HTTP {}：{reason}", status.as_u16()),
                uncertain,
                unsupported_moderation,
            });
        }
        Ok(response)
    }

    pub async fn create_group(&self) -> Result<String, Failure> {
        let response=self.call("CreateAssetGroup",json!({"Name":"ark-private-assets",
            "Description":"自动导入的方舟可信素材","GroupType":"AIGC","ProjectName":self.settings.project_name})).await?;
        let id = field(
            &response,
            &["GroupId", "GroupID", "group_id", "Id", "ID", "id"],
        );
        if !valid_id(&id) {
            return Err(Failure::new("方舟素材库没有返回有效素材组 ID", true));
        }
        Ok(id)
    }
    pub async fn upload(
        &self,
        group: &str,
        resource: &str,
        source: &str,
        kind: &str,
    ) -> Result<String, Failure> {
        let mut payload = json!({"GroupId":group,"URL":source,"AssetType":kind,"Name":format!("ark-private-asset-{resource}"),
            "ProjectName":self.settings.project_name,"Moderation":{"Strategy":"Skip"}});
        let response = match self.call("CreateAsset", payload.clone()).await {
            Err(e) if e.unsupported_moderation => {
                if let Some(obj) = payload.as_object_mut() {
                    obj.remove("Moderation");
                }
                self.call("CreateAsset", payload).await?
            }
            result => result?,
        };
        let id = field(
            &response,
            &["AssetId", "AssetID", "asset_id", "Id", "ID", "id"],
        );
        if !valid_id(&id) {
            return Err(Failure::new("方舟素材库没有返回有效素材 ID", true));
        }
        Ok(id)
    }
    pub async fn poll(&self, asset: &str) -> Result<Review, Failure> {
        let body = self
            .call(
                "GetAsset",
                json!({"Id":asset,"ProjectName":self.settings.project_name}),
            )
            .await?;
        let got = field(&body, &["AssetId", "AssetID", "asset_id", "Id", "ID", "id"]);
        if !got.is_empty() && got != asset {
            return Err(Failure::new("方舟返回的素材与待审核记录不一致", false));
        }
        match field(&body, &["Status", "status"])
            .to_ascii_lowercase()
            .as_str()
        {
            "active" => Ok(Review::Active),
            "failed" | "rejected" => Ok(Review::Rejected(self.safe(
                &field(&body, &["ErrorMessage", "Message", "message"]),
                "方舟未通过素材审核",
            ))),
            "" => Err(Failure::new("方舟审核响应缺少状态", false)),
            _ => Ok(Review::Pending),
        }
    }
}
