//! 云厂商直连请求签名实现（零新增外部依赖，基于 `hmac` / `sha2` / `hex` / `chrono` / `url`）：
//! - AWS SigV4（`aws-sigv4`，如 AWS Bedrock Runtime）
//! - 腾讯云 TC3-HMAC-SHA256（`tc3`，如腾讯混元生图/生视频）
//! - 火山引擎 V4（`volcengine-v4`，如火山即梦官方直连）

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let mut mac =
        HmacSha256::new_from_slice(key).map_err(|_| "HMAC 密钥初始化失败".to_string())?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

pub fn canonical_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

pub fn canonical_query(url: &Url) -> String {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (aws_uri_encode(&k, true), aws_uri_encode(&v, true)))
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved || (!encode_slash && byte == b'/') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

fn canonical_path(url: &Url) -> String {
    let raw = url.path();
    if raw.is_empty() {
        "/".to_string()
    } else {
        raw.to_string()
    }
}

fn canonical_headers_map(url: &Url, headers: &HeaderMap) -> (String, String) {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    map.insert("host".to_string(), canonical_host(url));

    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "authorization" | "user-agent" | "content-length" | "expect"
        ) {
            continue;
        }
        let cleaned = value
            .to_str()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        map.entry(lower)
            .and_modify(|existing| {
                existing.push(',');
                existing.push_str(&cleaned);
            })
            .or_insert(cleaned);
    }

    let mut canonical = String::new();
    let mut signed_keys = Vec::with_capacity(map.len());
    for (k, v) in &map {
        canonical.push_str(k);
        canonical.push(':');
        canonical.push_str(v);
        canonical.push('\n');
        signed_keys.push(k.as_str());
    }
    (canonical, signed_keys.join(";"))
}

fn infer_aws_region(url: &Url, service: &str) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let svc_lower = service.to_ascii_lowercase();
    let parts: Vec<&str> = host.split('.').collect();
    for (idx, part) in parts.iter().enumerate() {
        if part.starts_with(&svc_lower) && idx + 1 < parts.len() {
            return parts[idx + 1].to_string();
        }
    }
    String::new()
}

/// AWS SigV4 请求签名（对齐 `backend/internal/generation/protocol_auth.go:SignProtocolAWSV4`）。
#[allow(clippy::too_many_arguments)]
pub fn sign_aws_sigv4(
    method: &str,
    url: &Url,
    headers: &mut HeaderMap,
    body: &[u8],
    access_key: &str,
    secret_key: &str,
    service: &str,
    region_opt: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    sign_aws_sigv4_with_digest(
        method, url, headers, sha256_hex(body), access_key, secret_key, service, region_opt, now,
    )
}

/// 媒体入库时已计算完整内容摘要，上传时复用以保持流式发送。
#[allow(clippy::too_many_arguments)]
pub fn sign_aws_sigv4_with_digest(
    method: &str,
    url: &Url,
    headers: &mut HeaderMap,
    payload_hash: String,
    access_key: &str,
    secret_key: &str,
    service: &str,
    region_opt: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    if payload_hash.len() != 64 || !payload_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("无效的内容摘要".to_owned());
    }
    let ak = access_key.trim();
    let sk = secret_key.trim();
    if ak.is_empty() || sk.is_empty() {
        return Err("AWS SigV4 鉴权需要 Access Key ID 和 Secret Access Key".to_string());
    }
    let service_name = if service.trim().is_empty() {
        "bedrock"
    } else {
        service.trim()
    };
    let region = if !region_opt.trim().is_empty() {
        region_opt.trim().to_string()
    } else {
        infer_aws_region(url, service_name)
    };
    if region.is_empty() {
        return Err(
            "AWS SigV4 鉴权无法从 Base URL 推断 region，请使用包含区域的 Bedrock Runtime 地址"
                .to_string(),
        );
    }

    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    headers.insert(
        HeaderName::from_static("x-amz-date"),
        HeaderValue::from_str(&amz_date).map_err(|_| "无效的 x-amz-date 头".to_string())?,
    );
    headers.insert(
        HeaderName::from_static("x-amz-content-sha256"),
        HeaderValue::from_str(&payload_hash)
            .map_err(|_| "无效的 x-amz-content-sha256 头".to_string())?,
    );

    let (canon_headers, signed_headers) = canonical_headers_map(url, headers);
    let canonical_request = [
        method.trim().to_ascii_uppercase(),
        canonical_path(url),
        canonical_query(url),
        canon_headers,
        signed_headers.clone(),
        payload_hash,
    ]
    .join("\n");

    let scope = format!("{date_stamp}/{region}/{service_name}/aws4_request");
    let string_to_sign = [
        "AWS4-HMAC-SHA256".to_string(),
        amz_date,
        scope.clone(),
        sha256_hex(canonical_request.as_bytes()),
    ]
    .join("\n");

    let date_key = hmac_sha256(format!("AWS4{sk}").as_bytes(), date_stamp.as_bytes())?;
    let region_key = hmac_sha256(&date_key, region.as_bytes())?;
    let service_key = hmac_sha256(&region_key, service_name.as_bytes())?;
    let signing_key = hmac_sha256(&service_key, b"aws4_request")?;
    let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

    let auth_val = format!(
        "AWS4-HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_str(&auth_val).map_err(|_| "无效的 Authorization 头".to_string())?,
    );
    Ok(())
}

/// 腾讯云 TC3-HMAC-SHA256 请求签名（对齐 `backend/internal/generation/protocol_auth.go:SignProtocolTC3`）。
#[allow(clippy::too_many_arguments)]
pub fn sign_tc3(
    method: &str,
    url: &Url,
    headers: &mut HeaderMap,
    body: &[u8],
    secret_id: &str,
    secret_key: &str,
    service: &str,
    region_opt: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let sid = secret_id.trim();
    let sk = secret_key.trim();
    if sid.is_empty() || sk.is_empty() {
        return Err("腾讯云 TC3 鉴权需要 SecretId 和 SecretKey".to_string());
    }
    let service_name = if service.trim().is_empty() {
        "hunyuan"
    } else {
        service.trim()
    };

    let timestamp = now.timestamp();
    let date_stamp = now.format("%Y-%m-%d").to_string();
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/json")
        .to_string();

    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(&content_type).map_err(|_| "无效的 Content-Type 头".to_string())?,
    );
    headers.insert(
        HeaderName::from_static("x-tc-timestamp"),
        HeaderValue::from_str(&timestamp.to_string())
            .map_err(|_| "无效的 x-tc-timestamp 头".to_string())?,
    );
    let region = region_opt.trim();
    if !region.is_empty() {
        headers.insert(
            HeaderName::from_static("x-tc-region"),
            HeaderValue::from_str(region).map_err(|_| "无效的 x-tc-region 头".to_string())?,
        );
    }

    let canon_headers = format!(
        "content-type:{}\nhost:{}\n",
        content_type.to_ascii_lowercase(),
        canonical_host(url)
    );
    let signed_headers = "content-type;host";
    let canonical_request = [
        method.trim().to_ascii_uppercase(),
        canonical_path(url),
        canonical_query(url),
        canon_headers,
        signed_headers.to_string(),
        sha256_hex(body),
    ]
    .join("\n");

    let scope = format!("{date_stamp}/{service_name}/tc3_request");
    let string_to_sign = [
        "TC3-HMAC-SHA256".to_string(),
        timestamp.to_string(),
        scope.clone(),
        sha256_hex(canonical_request.as_bytes()),
    ]
    .join("\n");

    let secret_date = hmac_sha256(format!("TC3{sk}").as_bytes(), date_stamp.as_bytes())?;
    let secret_service = hmac_sha256(&secret_date, service_name.as_bytes())?;
    let secret_signing = hmac_sha256(&secret_service, b"tc3_request")?;
    let signature = hex::encode(hmac_sha256(&secret_signing, string_to_sign.as_bytes())?);

    let auth_val = format!(
        "TC3-HMAC-SHA256 Credential={sid}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_str(&auth_val).map_err(|_| "无效的 Authorization 头".to_string())?,
    );
    Ok(())
}

/// 火山引擎 V4 请求签名（密钥派生直接以 `secret_key` 为 HMAC 初始密钥，无 `"AWS4"` 前缀）。
#[allow(clippy::too_many_arguments)]
pub fn sign_volcengine_v4(
    method: &str,
    url: &Url,
    headers: &mut HeaderMap,
    body: &[u8],
    access_key: &str,
    secret_key: &str,
    service: &str,
    region_opt: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let ak = access_key.trim();
    let sk = secret_key.trim();
    if ak.is_empty() || sk.is_empty() {
        return Err("火山引擎 V4 鉴权需要 Access Key 和 Secret Key".to_string());
    }
    let service_name = service.trim();
    if service_name.is_empty() {
        return Err("火山引擎 V4 鉴权缺少 service".to_string());
    }
    let region = if region_opt.trim().is_empty() {
        "cn-north-1"
    } else {
        region_opt.trim()
    };

    let x_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(body);

    headers.insert(
        HeaderName::from_static("x-date"),
        HeaderValue::from_str(&x_date).map_err(|_| "无效的 x-date 头".to_string())?,
    );
    headers.insert(
        HeaderName::from_static("x-content-sha256"),
        HeaderValue::from_str(&payload_hash)
            .map_err(|_| "无效的 x-content-sha256 头".to_string())?,
    );

    let (canon_headers, signed_headers) = canonical_headers_map(url, headers);
    let canonical_request = [
        method.trim().to_ascii_uppercase(),
        canonical_path(url),
        canonical_query(url),
        canon_headers,
        signed_headers.clone(),
        payload_hash,
    ]
    .join("\n");

    let scope = format!("{date_stamp}/{region}/{service_name}/request");
    let string_to_sign = [
        "HMAC-SHA256".to_string(),
        x_date,
        scope.clone(),
        sha256_hex(canonical_request.as_bytes()),
    ]
    .join("\n");

    let k_date = hmac_sha256(sk.as_bytes(), date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service_name.as_bytes())?;
    let k_signing = hmac_sha256(&k_service, b"request")?;
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes())?);

    let auth_val = format!(
        "HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_str(&auth_val).map_err(|_| "无效的 Authorization 头".to_string())?,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn fixed_time() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 25, 4, 0, 0).unwrap()
    }

    #[test]
    fn signs_aws_sigv4_with_region_inference_and_sorted_headers() {
        let url =
            Url::parse("https://bedrock-runtime.us-east-1.amazonaws.com/model/test/converse?b=2&a=1")
                .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        sign_aws_sigv4(
            "POST",
            &url,
            &mut headers,
            br#"{"ok":true}"#,
            "AKIAEXAMPLE",
            "SECRETEXAMPLE",
            "bedrock",
            "",
            fixed_time(),
        )
        .unwrap();

        let auth = headers
            .get(reqwest::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20261225/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date, Signature="
        ));
        assert_eq!(
            headers.get("x-amz-date").unwrap().to_str().unwrap(),
            "20261225T040000Z"
        );
        assert!(headers.get("x-amz-content-sha256").is_some());

        // Missing keys fail explicitly
        let mut empty_h = HeaderMap::new();
        assert!(sign_aws_sigv4(
            "POST",
            &url,
            &mut empty_h,
            b"",
            "AK",
            "",
            "bedrock",
            "us-east-1",
            fixed_time()
        )
        .is_err());
    }

    #[test]
    fn signs_tc3_and_volcengine_v4() {
        let tc_url = Url::parse("https://hunyuan.tencentcloudapi.com/").unwrap();
        let mut tc_h = HeaderMap::new();
        sign_tc3(
            "POST",
            &tc_url,
            &mut tc_h,
            br#"{"Prompt":"hi"}"#,
            "AKID123",
            "SK123",
            "hunyuan",
            "ap-guangzhou",
            fixed_time(),
        )
        .unwrap();
        let tc_auth = tc_h
            .get(reqwest::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(tc_auth.starts_with(
            "TC3-HMAC-SHA256 Credential=AKID123/2026-12-25/hunyuan/tc3_request, SignedHeaders=content-type;host, Signature="
        ));
        assert_eq!(
            tc_h.get("x-tc-region").unwrap().to_str().unwrap(),
            "ap-guangzhou"
        );
        assert!(tc_h.get("x-tc-timestamp").is_some());

        let vc_url =
            Url::parse("https://visual.volcengineapi.com/?Action=CVProcess&Version=2022-08-31")
                .unwrap();
        let mut vc_h = HeaderMap::new();
        vc_h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        sign_volcengine_v4(
            "POST",
            &vc_url,
            &mut vc_h,
            br#"{"req_key":"jimeng"}"#,
            "VCAK",
            "VCSK",
            "cv",
            "cn-north-1",
            fixed_time(),
        )
        .unwrap();
        let vc_auth = vc_h
            .get(reqwest::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(vc_auth.starts_with(
            "HMAC-SHA256 Credential=VCAK/20261225/cn-north-1/cv/request, SignedHeaders=content-type;host;x-content-sha256;x-date, Signature="
        ));
        assert_eq!(vc_h.get("x-date").unwrap().to_str().unwrap(), "20261225T040000Z");

        // Missing service fails for Volcengine V4
        assert!(sign_volcengine_v4(
            "POST",
            &vc_url,
            &mut HeaderMap::new(),
            b"",
            "VCAK",
            "VCSK",
            "",
            "cn-north-1",
            fixed_time()
        )
        .is_err());
    }
}
