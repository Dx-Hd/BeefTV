//! 受保护的产物下载只重试 GET。仅在强 ETag、实际来源和字节范围均一致时拼接。
use super::SafeHttpClient;
use reqwest::{
    Method, Response, StatusCode,
    header::{
        ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap,
        HeaderValue, IF_RANGE, RANGE,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

#[derive(Default, Serialize, Deserialize)]
pub struct PartialDownload {
    #[serde(skip)]
    pub bytes: Vec<u8>,
    etag: String,
    target: String,
    total: usize,
    mime: Option<String>,
}

fn validator(raw: &str) -> bool {
    (2..=1024).contains(&raw.len())
        && raw.starts_with('"')
        && raw.ends_with('"')
        && raw.as_bytes()[1..raw.len() - 1]
            .iter()
            .all(|b| matches!(b, 0x21 | 0x23..=0x7e))
}

fn matches_range(response: &Response, start: usize, total: usize) -> bool {
    let Some(range) = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("bytes "))
    else {
        return false;
    };
    let Some((offsets, declared)) = range.split_once('/') else {
        return false;
    };
    let Some((first, last)) = offsets.split_once('-') else {
        return false;
    };
    first.parse() == Ok(start)
        && last.parse() == Ok(total - 1)
        && declared.parse() == Ok(total)
        && response
            .content_length()
            .is_none_or(|n| n == (total - start) as u64)
}

impl PartialDownload {
    pub fn resumable(&self, max: usize) -> bool {
        !self.bytes.is_empty()
            && self.bytes.len() < self.total
            && self.total <= max
            && validator(&self.etag)
    }

    fn accept(&mut self, response: &Response, max: usize) -> bool {
        let value = |key| {
            response
                .headers()
                .get(key)
                .and_then(|h| h.to_str().ok())
                .unwrap_or("")
        };
        if !matches!(value(CONTENT_ENCODING), "" | "identity") {
            return false;
        }
        let target = hex::encode(Sha256::digest(response.url().as_str()));
        let etag = value(ETAG);
        if response.status() == StatusCode::PARTIAL_CONTENT {
            return self.resumable(max)
                && self.etag == etag
                && self.target == target
                && matches_range(response, self.bytes.len(), self.total);
        }
        if response.status() != StatusCode::OK || response.headers().contains_key(CONTENT_RANGE) {
            return false;
        }
        let size = response.content_length().unwrap_or_default();
        if size > max as u64 {
            return false;
        }
        self.bytes.clear();
        self.target = target;
        self.etag = if validator(etag) {
            etag.to_owned()
        } else {
            String::new()
        };
        self.total = size as usize;
        self.mime = value(CONTENT_TYPE)
            .split(';')
            .next()
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 128)
            .map(str::to_ascii_lowercase);
        true
    }
}

impl SafeHttpClient {
    pub async fn download_image(
        &self,
        source: &str,
        headers: &HeaderMap,
        progress: &mut PartialDownload,
        max: usize,
    ) -> Option<(Vec<u8>, Option<String>)> {
        let url = Url::parse(source).ok()?;
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        for _ in 0..3 {
            let mut request = headers.clone();
            request.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
            request.remove(RANGE);
            request.remove(IF_RANGE);
            let resume = progress.resumable(max);
            if resume {
                request.insert(
                    RANGE,
                    HeaderValue::from_str(&format!("bytes={}-", progress.bytes.len())).ok()?,
                );
                request.insert(IF_RANGE, HeaderValue::from_str(&progress.etag).ok()?);
            }
            use crate::evidence::{Kind, capture};
            enum Incomplete {
                Retry,
                Stop,
            }
            let step = capture(Kind::Download, async {
                let mut response = self
                    .send_json(Method::GET, source, request, None)
                    .await
                    .map_err(|_| Incomplete::Stop)?;
                if !response.status().is_success() {
                    if resume && matches!(response.status().as_u16(), 400 | 412 | 416) {
                        *progress = PartialDownload::default();
                        return Err(Incomplete::Retry);
                    }
                    return Err(Incomplete::Stop);
                }
                if !progress.accept(&response, max) {
                    *progress = PartialDownload::default();
                    if resume {
                        return Err(Incomplete::Retry);
                    }
                    return Err(Incomplete::Stop);
                }
                let before = progress.bytes.len();
                loop {
                    match response.chunk().await {
                        Ok(Some(chunk)) => {
                            let len = progress
                                .bytes
                                .len()
                                .checked_add(chunk.len())
                                .ok_or(Incomplete::Stop)?;
                            if len > max || (progress.total > 0 && len > progress.total) {
                                *progress = PartialDownload::default();
                                return Err(Incomplete::Stop);
                            }
                            progress.bytes.extend_from_slice(&chunk);
                        }
                        Ok(None)
                            if progress.total == 0 || progress.bytes.len() == progress.total =>
                        {
                            let complete = std::mem::take(progress);
                            return Ok((complete.bytes, complete.mime));
                        }
                        _ => break,
                    }
                }
                if progress.bytes.len() <= before || !progress.resumable(max) {
                    return Err(Incomplete::Stop);
                }
                Err(Incomplete::Retry)
            })
            .await;
            match step {
                Ok(result) => return Some(result),
                Err(Incomplete::Retry) => continue,
                Err(Incomplete::Stop) => return None,
            }
        }
        None
    }
}
