//! S3 兼容参考副本与历史远端原件。工作区原件默认保存在本地。

mod reference;
mod reuse;
pub use reference::{bound_read_url, test_connectivity, upload_reference, validate_binding};
pub use reuse::{ReferenceLease, ReferenceSource, prepare_reference};

use beeftv_core::crypto;
use beeftv_providers::{
    client::SafeHttpClient,
    cloud_sign::{aws_uri_encode, hmac_sha256, sha256_hex, sign_aws_sigv4, sign_aws_sigv4_with_digest},
};
use chrono::{DateTime, Utc};
use reqwest::{
    header::{HeaderMap, HeaderValue, CONTENT_TYPE},
    Method,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::Url;

pub const CONFIG_FILENAME: &str = "reference-storage.json";
const PRESIGN_EXPIRES_SECS: u64 = 3600;

#[derive(Debug, Error)]
pub enum R2Error {
    #[error("对象存储未启用")]
    Disabled,
    #[error("对象存储配置无效: {0}")]
    InvalidConfig(String),
    #[error("配置加密或解密失败: {0}")]
    Crypto(String),
    #[error("存储配置 IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("对象存储请求失败: {0}")]
    Upstream(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceStorageConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default)]
    pub secret_access_key: String,
    #[serde(default, alias = "publicBaseURL")]
    pub public_base_url: String,
}

fn default_region() -> String {
    "auto".to_string()
}

impl Default for ReferenceStorageConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            bucket: String::new(),
            region: default_region(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            public_base_url: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicReferenceStorageConfig {
    pub enabled: bool,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub has_secret: bool,
    #[serde(rename = "publicBaseURL")]
    pub public_base_url: String,
}

impl ReferenceStorageConfig {
    pub fn to_public(&self) -> PublicReferenceStorageConfig {
        PublicReferenceStorageConfig {
            enabled: self.enabled,
            endpoint: self.endpoint.clone(),
            bucket: self.bucket.clone(),
            region: self.region.clone(),
            access_key_id: self.access_key_id.clone(),
            has_secret: !self.secret_access_key.is_empty(),
            public_base_url: self.public_base_url.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), R2Error> {
        if !is_valid_bucket_name(&self.bucket)
            || self.access_key_id.trim().is_empty()
            || self.secret_access_key.trim().is_empty()
            || self.region.trim().is_empty()
        {
            return Err(R2Error::InvalidConfig(
                "请填写合法的存储桶名称、区域和完整访问密钥".to_string(),
            ));
        }

        validate_storage_url(&self.endpoint)?;
        if !self.public_base_url.trim().is_empty() {
            validate_storage_url(&self.public_base_url)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct EncryptedEnvelope {
    #[serde(rename = "encryptedConfig")]
    encrypted_config: String,
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CONFIG_FILENAME)
}

fn is_valid_bucket_name(raw: &str) -> bool {
    let b = raw.trim();
    if b.len() < 3 || b.len() > 63 {
        return false;
    }
    let bytes = b.as_bytes();
    let edge_ok = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !edge_ok(bytes[0]) || !edge_ok(bytes[bytes.len() - 1]) {
        return false;
    }
    bytes
        .iter()
        .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
}

fn validate_storage_url(raw: &str) -> Result<Url, R2Error> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|_| R2Error::InvalidConfig("对象存储端点或公网地址无效".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(R2Error::InvalidConfig(
            "对象存储端点和公网地址须不含认证信息或查询参数".to_string(),
        ));
    }
    if parsed.scheme() == "http" {
        let host = parsed.host_str().unwrap_or("");
        let is_loopback = host.eq_ignore_ascii_case("localhost")
            || host == "127.0.0.1"
            || host == "::1"
            || host == "[::1]";
        let policy = beeftv_providers::outbound::OutboundPolicy::from_env();
        if !is_loopback && !policy.allow_private_upstreams {
            return Err(R2Error::InvalidConfig(
                "生产环境对象存储端点和公网地址必须使用 HTTPS".to_string(),
            ));
        }
    }
    Ok(parsed)
}

pub fn load_config(data_dir: &Path) -> Result<ReferenceStorageConfig, R2Error> {
    let path = config_path(data_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReferenceStorageConfig::default());
        }
        Err(err) => return Err(R2Error::Io(err)),
    };
    let env: EncryptedEnvelope = serde_json::from_str(&raw)
        .map_err(|_| R2Error::InvalidConfig("对象存储配置文件损坏".to_string()))?;
    if env.encrypted_config.trim().is_empty() {
        return Err(R2Error::InvalidConfig("对象存储加密配置为空".to_string()));
    }
    let plain = crypto::decrypt(data_dir, &env.encrypted_config)
        .map_err(|e| R2Error::Crypto(e.to_string()))?;
    let cfg: ReferenceStorageConfig = serde_json::from_str(&plain)
        .map_err(|_| R2Error::InvalidConfig("对象存储配置内容损坏".to_string()))?;
    Ok(cfg)
}

pub fn save_config(
    data_dir: &Path,
    mut cfg: ReferenceStorageConfig,
) -> Result<PublicReferenceStorageConfig, R2Error> {
    std::fs::create_dir_all(data_dir)?;
    let previous = match load_config(data_dir) {
        Ok(p) => p,
        Err(err) => {
            if cfg.enabled && cfg.secret_access_key.trim().is_empty() {
                return Err(R2Error::InvalidConfig(format!(
                    "原配置无法读取（{err}），请重新填写 Secret Key 后保存"
                )));
            }
            ReferenceStorageConfig::default()
        }
    };

    cfg.endpoint = cfg.endpoint.trim().trim_end_matches('/').to_string();
    cfg.bucket = cfg.bucket.trim().to_string();
    cfg.region = if cfg.region.trim().is_empty() {
        default_region()
    } else {
        cfg.region.trim().to_string()
    };
    cfg.access_key_id = cfg.access_key_id.trim().to_string();
    cfg.public_base_url = cfg.public_base_url.trim().trim_end_matches('/').to_string();

    if cfg.secret_access_key.trim().is_empty() {
        if previous.access_key_id != cfg.access_key_id && !previous.secret_access_key.is_empty() {
            return Err(R2Error::InvalidConfig(
                "更换 Access Key 后请重新填写对应 Secret Key".to_string(),
            ));
        }
        cfg.secret_access_key = previous.secret_access_key;
    } else {
        cfg.secret_access_key = cfg.secret_access_key.trim().to_string();
    }

    if cfg.enabled {
        cfg.validate()?;
    }

    let plain = serde_json::to_string(&cfg)
        .map_err(|e| R2Error::InvalidConfig(e.to_string()))?;
    let encrypted = crypto::encrypt(data_dir, &plain)
        .map_err(|e| R2Error::Crypto(e.to_string()))?;
    let body = serde_json::to_vec(&EncryptedEnvelope {
        encrypted_config: encrypted,
    })
    .map_err(|e| R2Error::InvalidConfig(e.to_string()))?;

    let tmp_path = data_dir.join(format!(".reference-storage-{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    let final_path = config_path(data_dir);
    if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(R2Error::Io(err));
    }
    reuse::config_changed(data_dir);
    Ok(cfg.to_public())
}

fn is_virtual_hosted_only(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower.ends_with(".myqcloud.com") || lower.ends_with(".aliyuncs.com")
}

fn normalize_object_key(key: &str) -> Result<String, R2Error> {
    let clean = key.trim().trim_start_matches('/');
    if clean.is_empty() || clean.contains('\\') || clean.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return Err(R2Error::InvalidConfig("非法的对象存储 Key".to_string()));
    }
    Ok(clean.to_string())
}

/// 生成对象 PUT/GET/DELETE 目标 URL（Cloudflare R2 默认 path-style `<endpoint>/<bucket>/<key>`）。
pub fn object_endpoint_url(cfg: &ReferenceStorageConfig, key: &str) -> Result<Url, R2Error> {
    let clean_key = normalize_object_key(key)?;
    let mut base = Url::parse(cfg.endpoint.trim())
        .map_err(|_| R2Error::InvalidConfig("对象存储 Endpoint 无效".to_string()))?;
    let host = base.host_str().unwrap_or("").to_ascii_lowercase();
    let bucket_prefix = format!("{}.", cfg.bucket.to_ascii_lowercase());
    let base_path = base.path().trim_end_matches('/');

    let final_path = if host.starts_with(&bucket_prefix) {
        format!("{base_path}/{clean_key}")
    } else if is_virtual_hosted_only(&host) && base_path.is_empty() {
        let new_host = match base.port() {
            Some(port) => format!("{}.{}:{}", cfg.bucket, base.host_str().unwrap_or(""), port),
            None => format!("{}.{}", cfg.bucket, base.host_str().unwrap_or("")),
        };
        base.set_host(Some(&new_host))
            .map_err(|_| R2Error::InvalidConfig("构造虚拟主机域名失败".to_string()))?;
        format!("/{clean_key}")
    } else if base_path.eq_ignore_ascii_case(&format!("/{}", cfg.bucket))
        || base_path
            .to_ascii_lowercase()
            .ends_with(&format!("/{}", cfg.bucket.to_ascii_lowercase()))
    {
        format!("{base_path}/{clean_key}")
    } else {
        format!("{base_path}/{}/{clean_key}", cfg.bucket)
    };

    base.set_path(&final_path);
    base.set_query(None);
    base.set_fragment(None);
    Ok(base)
}

pub fn sign_s3_request_headers(
    method: &str,
    url: &Url,
    headers: &mut HeaderMap,
    body: &[u8],
    cfg: &ReferenceStorageConfig,
    now: DateTime<Utc>,
) -> Result<(), R2Error> {
    sign_aws_sigv4(
        method,
        url,
        headers,
        body,
        &cfg.access_key_id,
        &cfg.secret_access_key,
        "s3",
        &cfg.region,
        now,
    )
    .map_err(R2Error::InvalidConfig)
}

/// 签发 S3/R2 私有桶 GET 预签名 URL（默认有效期 3600 秒，`UNSIGNED-PAYLOAD`）。
pub fn presign_s3_get_url(
    cfg: &ReferenceStorageConfig,
    key: &str,
    expires_secs: u64,
    now: DateTime<Utc>,
) -> Result<String, R2Error> {
    let mut url = object_endpoint_url(cfg, key)?;
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let scope = format!("{date_stamp}/{}/s3/aws4_request", cfg.region.trim());
    let credential = format!("{}/{scope}", cfg.access_key_id.trim());
    let host_header = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or("").to_ascii_lowercase()),
        None => url.host_str().unwrap_or("").to_ascii_lowercase(),
    };

    let mut query_items = [
        ("X-Amz-Algorithm".to_string(), "AWS4-HMAC-SHA256".to_string()),
        ("X-Amz-Credential".to_string(), credential),
        ("X-Amz-Date".to_string(), amz_date.clone()),
        ("X-Amz-Expires".to_string(), expires_secs.clamp(1, 604_800).to_string()),
        ("X-Amz-SignedHeaders".to_string(), "host".to_string()),
    ];
    query_items.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_query = query_items
        .iter()
        .map(|(k, v)| format!("{}={}", aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect::<Vec<_>>()
        .join("&");

    let canonical_request = [
        "GET".to_string(),
        url.path().to_string(),
        canonical_query.clone(),
        format!("host:{host_header}\n"),
        "host".to_string(),
        "UNSIGNED-PAYLOAD".to_string(),
    ]
    .join("\n");

    let string_to_sign = [
        "AWS4-HMAC-SHA256".to_string(),
        amz_date,
        scope,
        sha256_hex(canonical_request.as_bytes()),
    ]
    .join("\n");

    let date_key = hmac_sha256(
        format!("AWS4{}", cfg.secret_access_key.trim()).as_bytes(),
        date_stamp.as_bytes(),
    )
    .map_err(R2Error::Crypto)?;
    let region_key = hmac_sha256(&date_key, cfg.region.trim().as_bytes()).map_err(R2Error::Crypto)?;
    let service_key = hmac_sha256(&region_key, b"s3").map_err(R2Error::Crypto)?;
    let signing_key = hmac_sha256(&service_key, b"aws4_request").map_err(R2Error::Crypto)?;
    let signature = hex::encode(
        hmac_sha256(&signing_key, string_to_sign.as_bytes()).map_err(R2Error::Crypto)?,
    );

    let final_query = format!("{canonical_query}&X-Amz-Signature={signature}");
    url.set_query(Some(&final_query));
    Ok(url.to_string())
}

fn resolve_read_url(cfg: &ReferenceStorageConfig, key: &str) -> Result<String, R2Error> {
    let clean_key = normalize_object_key(key)?;
    if !cfg.public_base_url.trim().is_empty() {
        let base = cfg.public_base_url.trim().trim_end_matches('/');
        return Ok(format!("{base}/{clean_key}"));
    }
    presign_s3_get_url(cfg, &clean_key, PRESIGN_EXPIRES_SECS, Utc::now())
}

fn extract_s3_error_code(body: &str) -> Option<String> {
    let start = body.find("<Code>")? + "<Code>".len();
    let end = start + body[start..].find("</Code>")?;
    let code = body[start..end].trim();
    if code.is_empty()
        || code.len() > 64
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(code.to_string())
}

/// 上传字节至 Cloudflare R2 / S3；返回 `(object_url, public_url_if_public_base_configured)`。
async fn upload_bytes(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<(String, String), R2Error> {
    let size = bytes.len() as u64;
    let digest = sha256_hex(&bytes);
    let content = ObjectBody {
        body: bytes.into(),
        size,
        digest,
        content_type,
    };
    put_object(client, cfg, key, content, HeaderMap::new()).await
}

struct ObjectBody<'a> {
    body: reqwest::Body,
    size: u64,
    digest: String,
    content_type: &'a str,
}

async fn put_object(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    content: ObjectBody<'_>,
    mut headers: HeaderMap,
) -> Result<(String, String), R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let url = object_endpoint_url(cfg, key)?;
    let ObjectBody {
        body,
        size,
        digest,
        content_type,
    } = content;
    let mime = if content_type.trim().is_empty() {
        "application/octet-stream"
    } else {
        content_type.trim()
    };
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    sign_aws_sigv4_with_digest(
        "PUT", &url, &mut headers, digest,
        &cfg.access_key_id, &cfg.secret_access_key, "s3", &cfg.region, Utc::now(),
    ).map_err(R2Error::InvalidConfig)?;
    headers.insert(reqwest::header::CONTENT_LENGTH, HeaderValue::from(size));

    let resp = client
        .put_object(&url, headers, body)
        .await
        .map_err(|_| R2Error::Upstream("对象存储上传请求失败，请检查网络与存储端点".into()))?;
    let status = resp.status();
    if !status.is_success() {
        let err_body = resp.text().await.unwrap_or_default();
        return match extract_s3_error_code(&err_body) {
            Some(code) => Err(R2Error::Upstream(format!(
                "对象存储拒绝上传（HTTP {}，{code}），请检查存储桶名称、区域、密钥与读写权限",
                status.as_u16()
            ))),
            None => Err(R2Error::Upstream(format!(
                "对象存储拒绝上传（HTTP {}），请检查存储桶名称、区域、密钥与读写权限",
                status.as_u16()
            ))),
        };
    }
    let clean_key = normalize_object_key(key)?;
    let public_url = if !cfg.public_base_url.trim().is_empty() {
        format!("{}/{}", cfg.public_base_url.trim().trim_end_matches('/'), clean_key)
    } else {
        String::new()
    };
    Ok((url.to_string(), public_url))
}

/// 删除 S3/R2 远端对象（200/204/404 视为已清理）。
pub async fn delete_object(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
) -> Result<bool, R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let url = object_endpoint_url(cfg, key)?;
    let _deleting = if key
        .trim_start_matches('/')
        .starts_with("beeftv/references/")
    {
        Some(reuse::before_delete(&url).await)
    } else {
        None
    };
    let mut headers = HeaderMap::new();
    sign_s3_request_headers("DELETE", &url, &mut headers, &[], cfg, Utc::now())?;

    let resp = client
        .for_origin(url.as_str())
        .map_err(|_| R2Error::InvalidConfig("存储地址无效".into()))?
        .send_json(Method::DELETE, url.as_str(), headers, None)
        .await
        .map_err(|_| R2Error::Upstream("删除远端对象失败".into()))?;
    let status = resp.status();
    if status.as_u16() == 404 {
        return Ok(false);
    }
    if !status.is_success() {
        return Err(R2Error::Upstream(format!(
            "对象存储拒绝删除（HTTP {}）",
            status.as_u16()
        )));
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
