use super::{
    R2Error, ReferenceStorageConfig, delete_object, normalize_object_key, presign_s3_get_url,
    put_object, resolve_read_url, upload_bytes,
};
use crate::storage::LocalResourceStore;
use beeftv_providers::client::SafeHttpClient;
use chrono::Utc;
use reqwest::header::{HeaderMap, HeaderValue, RANGE};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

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

fn unreadable() -> R2Error {
    R2Error::Upstream("无法读取已上传的参考素材，请检查存储桶和分发地址".into())
}

// 若存储服务忽略 Range，也只比较前缀。不把临时签名地址或上游错误正文带入错误回执。
async fn verify_prefix(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    expected: &[u8],
) -> Result<String, R2Error> {
    let url = resolve_read_url(cfg, key)?;
    let mut headers = HeaderMap::new();
    headers.insert(RANGE, HeaderValue::from_static("bytes=0-511"));
    let mut response = client
        .for_origin(&url)
        .map_err(|_| unreadable())?
        .send_json(reqwest::Method::GET, &url, headers, None)
        .await
        .map_err(|_| unreadable())?;
    if !matches!(response.status().as_u16(), 200 | 206) || expected.is_empty() {
        return Err(unreadable());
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
            return Err(unreadable());
        }
        rest = &rest[n..];
    }
    Ok(url)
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
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let invalid = || R2Error::InvalidConfig("参考素材原件不可用或已变化".into());
    if resource_id.trim().is_empty() || size <= 0 {
        return Err(invalid());
    }
    let mut file = store
        .open_verified(object_key, size)
        .await
        .map_err(|_| invalid())?;
    let len = size as u64;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut sample = Vec::with_capacity(512);
    let mut total = 0;
    loop {
        let n = file.read(&mut buf).await.map_err(|_| invalid())?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > len {
            return Err(invalid());
        }
        hash.update(&buf[..n]);
        sample.extend_from_slice(&buf[..n.min(512 - sample.len())]);
    }
    if total != len {
        return Err(invalid());
    }
    file.rewind().await.map_err(|_| invalid())?;
    let digest = hex::encode(hash.finalize());
    let key = format!("beeftv/references/{digest}");
    put_object(client, cfg, &key, file.into(), len, digest, content_type).await?;
    verify_prefix(client, cfg, &key, &sample).await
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
        verify_prefix(client, cfg, &key, &bytes).await?;
        Ok(())
    }
    .await;
    if !private {
        delete_object(client, cfg, &key).await?;
    }
    check
}
