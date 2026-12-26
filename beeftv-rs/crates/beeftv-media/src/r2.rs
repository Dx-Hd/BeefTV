//! Cloudflare R2 / S3 兼容外部对象存储（1:1 对齐原 Go `backend/internal/referencestorage`）。
//!
//! 关键约束：
//! - 配置文件：`<data_dir>/reference-storage.json`，内容为 `{ "encryptedConfig": "enc:v1:..." }`（AES-256-GCM）
//! - 1核 1G 小内存 VPS 场景：上传与生成交付落入 R2 后移除本地副本，`GET /api/resources/{id}/content`
//!   返回 302 跳转至公开域名或 3600s 临时预签名 URL，由 R2 承载媒体播放与 Range 请求
//! - 零新增重型 AWS SDK 依赖：复用 `beeftv_providers::cloud_sign` 原生实现 S3 SigV4 与预签名 GET

use beeftv_core::crypto;
use beeftv_providers::{
    client::SafeHttpClient,
    cloud_sign::{aws_uri_encode, hmac_sha256, sha256_hex, sign_aws_sigv4, sign_aws_sigv4_with_digest},
};
use chrono::{DateTime, Utc};
use reqwest::{
    header::{HeaderMap, HeaderValue, CONTENT_TYPE, RANGE},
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

pub fn resolve_read_url(cfg: &ReferenceStorageConfig, key: &str) -> Result<String, R2Error> {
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
pub async fn upload_bytes(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<(String, String), R2Error> {
    let size = bytes.len() as u64;
    let digest = sha256_hex(&bytes);
    put_object(client, cfg, key, bytes.into(), size, digest, content_type).await
}

pub async fn upload_stored(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    stored: &crate::storage::StoredObject,
) -> Result<(String, String), R2Error> {
    let file = tokio::fs::File::open(&stored.absolute_path).await?;
    let size = file.metadata().await?.len();
    if i64::try_from(size).ok() != Some(stored.size) {
        return Err(R2Error::Io(std::io::Error::other("上传前媒体长度已变化")));
    }
    put_object(
        client, cfg, key, file.into(), size,
        stored.etag.trim_matches('"').to_owned(), &stored.mime_type,
    ).await
}

async fn put_object(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    body: reqwest::Body,
    size: u64,
    digest: String,
    content_type: &str,
) -> Result<(String, String), R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let url = object_endpoint_url(cfg, key)?;
    let mut headers = HeaderMap::new();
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
    let mut headers = HeaderMap::new();
    sign_s3_request_headers("DELETE", &url, &mut headers, &[], cfg, Utc::now())?;

    let resp = client
        .send_json(Method::DELETE, url.as_str(), headers, None)
        .await
        .map_err(|e| R2Error::Upstream(format!("删除远端对象失败: {e}")))?;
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

/// 连通性自检：上传探测对象 -> Range GET 读取比对字节 -> 公开桶模式清理探测对象。
pub async fn test_connectivity(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
) -> Result<(), R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let is_private = cfg.public_base_url.trim().is_empty();
    let probe_key = if is_private {
        "beeftv/probes/connectivity-probe.txt".to_string()
    } else {
        format!("beeftv/probes/{}.txt", uuid::Uuid::new_v4())
    };
    let probe_bytes = b"beeftv-r2-connectivity-probe-ok!".to_vec();
    let _ = upload_bytes(client, cfg, &probe_key, probe_bytes.clone(), "text/plain").await?;

    let read_url = resolve_read_url(cfg, &probe_key)?;
    let mut probe_headers = HeaderMap::new();
    probe_headers.insert(RANGE, HeaderValue::from_static("bytes=0-31"));
    let get_resp = client
        .send_json(Method::GET, &read_url, probe_headers, None)
        .await
        .map_err(|e| R2Error::Upstream(format!("探针上传成功，但读取链接失败: {e}")))?;
    let status = get_resp.status();
    let body = get_resp.bytes().await.unwrap_or_default();
    if !is_private {
        let _ = delete_object(client, cfg, &probe_key).await;
    }

    if !matches!(status.as_u16(), 200 | 206) {
        let code = extract_s3_error_code(&String::from_utf8_lossy(&body));
        return match code {
            Some(c) => Err(R2Error::Upstream(format!(
                "探针读取返回 HTTP {}（{c}），请检查公开访问域名或桶权限",
                status.as_u16()
            ))),
            None => Err(R2Error::Upstream(format!(
                "探针读取返回 HTTP {}，请检查公开访问域名或桶权限",
                status.as_u16()
            ))),
        };
    }
    if body.as_ref() != probe_bytes.as_slice() {
        return Err(R2Error::Upstream(
            "读取地址返回内容与上传探针不一致，请核对公网域名映射".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn config_encryption_roundtrip_and_secret_preservation() {
        let dir = std::env::temp_dir().join(format!("beeftv-r2-cfg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let pub1 = save_config(
            &dir,
            ReferenceStorageConfig {
                enabled: true,
                endpoint: "https://acct.r2.cloudflarestorage.com".into(),
                bucket: "beeftv-media".into(),
                region: "auto".into(),
                access_key_id: "r2-ak".into(),
                secret_access_key: "r2-sk-secret".into(),
                public_base_url: "https://cdn.example.com".into(),
            },
        )
        .unwrap();
        assert!(pub1.has_secret);

        let raw_disk = std::fs::read_to_string(dir.join(CONFIG_FILENAME)).unwrap();
        assert!(!raw_disk.contains("r2-sk-secret"));
        assert!(raw_disk.contains("enc:v1:"));

        // Saving with empty secret & same access_key_id preserves old secret
        let pub2 = save_config(
            &dir,
            ReferenceStorageConfig {
                enabled: true,
                endpoint: "https://acct.r2.cloudflarestorage.com".into(),
                bucket: "beeftv-media".into(),
                region: "auto".into(),
                access_key_id: "r2-ak".into(),
                secret_access_key: String::new(),
                public_base_url: "https://cdn.example.com".into(),
            },
        )
        .unwrap();
        assert!(pub2.has_secret);
        assert_eq!(load_config(&dir).unwrap().secret_access_key, "r2-sk-secret");

        let url = presign_s3_get_url(&load_config(&dir).unwrap(), "beeftv/resources/u/1.png", 3600, Utc::now()).unwrap();
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-Expires=3600"));
        assert!(url.contains("X-Amz-Signature="));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn object_endpoint_url_deduplicates_bucket_path_suffix() {
        let base_cfg = ReferenceStorageConfig {
            enabled: true,
            endpoint: "https://acct.r2.cloudflarestorage.com".into(),
            bucket: "my-bucket".into(),
            region: "auto".into(),
            access_key_id: "ak".into(),
            secret_access_key: "sk".into(),
            public_base_url: String::new(),
        };
        let suffix_cfg = ReferenceStorageConfig {
            endpoint: "https://acct.r2.cloudflarestorage.com/my-bucket".into(),
            ..base_cfg.clone()
        };
        assert_eq!(
            object_endpoint_url(&base_cfg, "beeftv/test.png").unwrap().as_str(),
            "https://acct.r2.cloudflarestorage.com/my-bucket/beeftv/test.png"
        );
        assert_eq!(
            object_endpoint_url(&suffix_cfg, "beeftv/test.png").unwrap().as_str(),
            "https://acct.r2.cloudflarestorage.com/my-bucket/beeftv/test.png"
        );
    }

    #[test]
    fn extract_s3_error_code_parses_r2_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>"#;
        assert_eq!(extract_s3_error_code(xml).as_deref(), Some("AccessDenied"));
        assert_eq!(extract_s3_error_code("<html>bad</html>"), None);
        assert_eq!(
            extract_s3_error_code("<Error><Code>bad code with spaces</Code></Error>"),
            None
        );
    }

    #[tokio::test]
    async fn mock_s3_upload_connectivity_and_delete() {
        let store: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let store_bg = Arc::clone(&store);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let st = Arc::clone(&store_bg);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = head.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let target = parts.next().unwrap_or("/");
                    let path = target.split('?').next().unwrap_or("/");
                    let content_len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = buf[header_end..header_end + content_len.min(buf.len() - header_end)].to_vec();
                    let has_sig = head.to_ascii_lowercase().contains("aws4-hmac-sha256")
                        || target.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256");

                    let resp = if !has_sig {
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                    } else if method == "PUT" {
                        st.lock().unwrap().insert(path.to_string(), body);
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                    } else if method == "GET" {
                        match st.lock().unwrap().get(path).cloned() {
                            Some(data) => format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                data.len()
                            )
                            .into_bytes()
                            .into_iter()
                            .chain(data)
                            .collect(),
                            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                        }
                    } else if method == "DELETE" {
                        st.lock().unwrap().remove(path);
                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                    } else {
                        b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                    };
                    let _ = sock.write_all(&resp).await;
                });
            }
        });

        let cfg = ReferenceStorageConfig {
            enabled: true,
            endpoint: format!("http://{addr}"),
            bucket: "test-bucket".into(),
            region: "auto".into(),
            access_key_id: "ak123".into(),
            secret_access_key: "sk456".into(),
            public_base_url: String::new(),
        };
        let client = SafeHttpClient::from_env().unwrap();
        test_connectivity(&client, &cfg).await.unwrap();
        upload_bytes(&client, &cfg, "beeftv/resources/u/hello.txt", b"hello-r2".to_vec(), "text/plain")
            .await
            .unwrap();
        assert!(delete_object(&client, &cfg, "beeftv/resources/u/hello.txt").await.unwrap());
        let dir = std::env::temp_dir().join(format!("beeftv-upload-{}", uuid::Uuid::new_v4()));
        let storage = crate::storage::LocalResourceStore::from_data_dir(&dir);
        let payload = vec![0x42; 192 * 1024 + 1];
        let stored = storage.put_bytes("u", "video", None, Some("video/mp4"), &payload).await.unwrap();
        upload_stored(&client, &cfg, "media/video.mp4", &stored).await.unwrap();
        assert_eq!(store.lock().unwrap().get("/test-bucket/media/video.mp4"), Some(&payload));
        tokio::fs::remove_dir_all(dir).await.unwrap();
        server.abort();
    }
}
