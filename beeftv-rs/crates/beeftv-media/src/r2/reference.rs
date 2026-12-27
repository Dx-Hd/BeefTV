use super::{
    R2Error, ReferenceSource, ReferenceStorageConfig, delete_object, normalize_object_key,
    prepare_reference, presign_s3_get_url, resolve_read_url, upload_bytes,
};
use crate::storage::LocalResourceStore;
use beeftv_providers::client::SafeHttpClient;
use chrono::Utc;
use reqwest::header::{HeaderMap, HeaderValue, RANGE};
use sha2::{Digest, Sha256};

/// 切换账号的参考桶不迁移旧版的远端原件。读取与删除均须匹配登记时的存储身份。
pub fn validate_binding(
    cfg: &ReferenceStorageConfig,
    endpoint: &str,
    bucket: &str,
    key: &str,
) -> Result<(), R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    if endpoint.trim_end_matches('/') != cfg.endpoint.trim_end_matches('/')
        || bucket != cfg.bucket
        || normalize_object_key(key)? != key
        || !key.starts_with("beeftv/resources/")
        || key.contains(['?', '#', '%'])
    {
        return Err(R2Error::InvalidConfig(
            "请恢复该资源原来的存储端点和存储桶".into(),
        ));
    }
    Ok(())
}

pub fn bound_read_url(
    cfg: &ReferenceStorageConfig,
    endpoint: &str,
    bucket: &str,
    key: &str,
    public_url: &str,
) -> Result<String, R2Error> {
    validate_binding(cfg, endpoint, bucket, key)?;
    if public_url.is_empty() || public_url.starts_with("/api/resources/") {
        // 原本是私有对象，后续新增的公共分发域名不代表该对象可以公开。
        return presign_s3_get_url(cfg, key, super::PRESIGN_EXPIRES_SECS, Utc::now());
    }
    if cfg.public_base_url.is_empty() || resolve_read_url(cfg, key)? != public_url {
        return Err(R2Error::InvalidConfig(
            "资源的原分发地址与当前配置不匹配".into(),
        ));
    }
    Ok(public_url.to_owned())
}

pub(super) fn unreadable() -> R2Error {
    R2Error::Upstream("无法读取已上传的参考素材，请检查存储桶和分发地址".into())
}

// 若存储服务忽略 Range，也只比较前缀。不把临时签名地址或上游错误正文带入错误回执。
pub(super) async fn verify_prefix(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    expected: &[u8],
    length: u64,
) -> Result<bool, R2Error> {
    let url = resolve_read_url(cfg, key)?;
    let mut headers = HeaderMap::new();
    headers.insert(RANGE, HeaderValue::from_static("bytes=0-511"));
    let mut response = client
        .for_origin(&url)
        .map_err(|_| unreadable())?
        .send_json(reqwest::Method::GET, &url, headers, None)
        .await
        .map_err(|_| unreadable())?;
    if response.status().as_u16() == 404 {
        return Ok(false);
    }
    if !matches!(response.status().as_u16(), 200 | 206) || expected.is_empty() {
        return Err(unreadable());
    }
    let size = if response.status().as_u16() == 206 {
        response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok()?.rsplit_once('/')?.1.parse::<u64>().ok())
    } else {
        response.content_length()
    };
    if size.is_some_and(|n| n != length) {
        return Ok(false);
    }
    let mut rest = expected;
    while !rest.is_empty() {
        let part = response
            .chunk()
            .await
            .map_err(|_| unreadable())?
            .ok_or_else(unreadable)?;
        let n = part.len().min(rest.len());
        if part[..n] != rest[..n] {
            return Ok(false);
        }
        rest = &rest[n..];
    }
    Ok(true)
}

/// 仅由生成任务为确需链接且已核对归属的本地素材创建副本，原件与数据库不变。
pub async fn upload_reference(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    store: &LocalResourceStore,
    object_key: &str,
    content_type: &str,
    size: i64,
    resource_id: &str,
) -> Result<String, R2Error> {
    let owner = object_key
        .strip_prefix("users/")
        .unwrap_or(object_key)
        .split_once('/')
        .map(|(owner, _)| owner)
        .ok_or_else(|| R2Error::InvalidConfig("参考素材缺少所属工作区".into()))?;
    let source = ReferenceSource {
        owner,
        resource_id,
        object_key,
        content_type,
        size,
        etag: "",
    };
    Ok(prepare_reference(client, cfg, store, source).await?.0)
}

pub async fn test_connectivity(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
) -> Result<(), R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let private = cfg.public_base_url.is_empty();
    let bytes = if private {
        b"beeftv-reference-check".to_vec()
    } else {
        uuid::Uuid::new_v4().to_string().into_bytes()
    };
    let key = format!("beeftv/references/{}", hex::encode(Sha256::digest(&bytes)));
    let check = async {
        upload_bytes(client, cfg, &key, bytes.clone(), "text/plain").await?;
        if !verify_prefix(client, cfg, &key, &bytes, bytes.len() as u64).await? {
            return Err(unreadable());
        }
        Ok(())
    }
    .await;
    if !private {
        delete_object(client, cfg, &key).await?;
    }
    check
}
