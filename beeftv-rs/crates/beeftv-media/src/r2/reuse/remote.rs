use super::source::{Local, invalid};
use crate::r2::{
    ObjectBody, R2Error, ReferenceStorageConfig, object_endpoint_url, put_object,
    reference::{unreadable, verify_prefix},
    resolve_read_url, sign_s3_request_headers,
};
use beeftv_providers::client::SafeHttpClient;
use chrono::Utc;
use reqwest::{
    Method,
    header::{CONTENT_LENGTH, HeaderMap, HeaderValue, IF_NONE_MATCH},
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const META: &str = "x-amz-meta-beeftv-sha256";

enum State {
    Verified,
    CheckPrefix,
    Missing,
    ConditionalCreate,
}

// Some S3-compatible endpoints do not implement HEAD or retain user metadata.
// Only on that cold path, validate the actual object with a bounded stream.
// Never infer a missing object from a timeout, throttle or server error.
async fn compare(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    local: &Local,
) -> Result<State, R2Error> {
    let url = resolve_read_url(cfg, key)?;
    let mut r = client
        .for_origin(&url)
        .map_err(|_| unreadable())?
        .send_json(Method::GET, &url, HeaderMap::new(), None)
        .await
        .map_err(|_| unreadable())?;
    match r.status().as_u16() {
        404 => return Ok(State::Missing),
        // S3 can mask a missing object as 403 without ListBucket. Only a
        // create-if-absent PUT is safe if both read probes were inconclusive.
        403 => return Ok(State::ConditionalCreate),
        200 => {}
        _ => return Err(unreadable()),
    }
    let mut hash = Sha256::new();
    let mut total = 0;
    while let Some(chunk) = r.chunk().await.map_err(|_| unreadable())? {
        total += chunk.len() as u64;
        if total > local.len {
            return Ok(State::Missing);
        }
        hash.update(&chunk);
    }
    if total != local.len {
        return Err(unreadable());
    }
    Ok(if hex::encode(hash.finalize()) == local.digest {
        State::Verified
    } else {
        State::Missing
    })
}

async fn probe(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    local: &Local,
) -> Result<State, R2Error> {
    let url = object_endpoint_url(cfg, key)?;
    let mut headers = HeaderMap::new();
    sign_s3_request_headers("HEAD", &url, &mut headers, &[], cfg, Utc::now())?;
    let r = client
        .for_origin(url.as_str())
        .map_err(|_| unreadable())?
        .send_json(Method::HEAD, url.as_str(), headers, None)
        .await
        .map_err(|_| unreadable())?;
    match r.status().as_u16() {
        404 => return Ok(State::Missing),
        403 => {
            return Ok(match compare(client, cfg, key, local).await? {
                State::Missing => State::ConditionalCreate,
                state => state,
            });
        }
        405 | 501 => return compare(client, cfg, key, local).await,
        200 => {}
        _ => return Err(unreadable()),
    }
    let len = r
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|h| h.to_str().ok()?.parse::<u64>().ok());
    let digest = r.headers().get(META).and_then(|h| h.to_str().ok());
    match (len, digest) {
        (Some(len), _) if len != local.len => Ok(State::Missing),
        (Some(_), Some(value)) if value == local.digest => Ok(State::CheckPrefix),
        (_, Some(value)) if value != local.digest => Ok(State::Missing),
        _ => compare(client, cfg, key, local).await,
    }
}

pub(super) async fn ensure(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    key: &str,
    mut local: Local,
    mime: &str,
) -> Result<(), R2Error> {
    let state = probe(client, cfg, key, &local).await?;
    if matches!(state, State::Verified) {
        return Ok(());
    }
    let mut sample = vec![0; local.len.min(512) as usize];
    local
        .file
        .read_exact(&mut sample)
        .await
        .map_err(|_| invalid())?;
    if matches!(state, State::CheckPrefix) {
        if verify_prefix(client, cfg, key, &sample, local.len).await? {
            return Ok(());
        }
        // A missing or stale CDN response doesn't prove that the authoritative
        // object is missing. Do not overwrite it to fix a distribution error.
        if !cfg.public_base_url.is_empty() {
            return Err(unreadable());
        }
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        META,
        HeaderValue::from_str(&local.digest).map_err(|_| invalid())?,
    );
    if matches!(state, State::ConditionalCreate) {
        headers.insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
    }
    local.file.rewind().await.map_err(|_| invalid())?;
    let content = ObjectBody {
        body: local.file.into(),
        size: local.len,
        digest: local.digest,
        content_type: mime,
    };
    // Do not reveal whether a forbidden probe masked absence or a denied object.
    put_object(client, cfg, key, content, headers)
        .await
        .map_err(|_| unreadable())?;
    // Read through the exact public or signed delivery origin. A successful
    // write or a private HEAD alone says nothing about CDN readability.
    if !verify_prefix(client, cfg, key, &sample, local.len).await? {
        return Err(unreadable());
    }
    Ok(())
}
