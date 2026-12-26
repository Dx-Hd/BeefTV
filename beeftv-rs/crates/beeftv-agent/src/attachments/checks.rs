use super::*;
use beeftv_providers::outbound::{is_always_blocked_ip, is_private_or_loopback_ip};
use std::net::IpAddr;
use url::{Host, Url};

pub(super) fn id(value: &str) -> Result<&str> {
    if !(1..=128).contains(&value.len())
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(AppError::bad_request("引用标识不正确"));
    }
    Ok(value)
}

fn blocked_ip(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    is_always_blocked_ip(ip) || is_private_or_loopback_ip(ip)
}

fn blocked_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return true;
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(k, _)| {
            let name = k.to_ascii_lowercase();
            matches!(
                name.as_str(),
                "key"
                    | "auth"
                    | "signature"
                    | "sig"
                    | "access_token"
                    | "token"
                    | "api_key"
                    | "apikey"
                    | "x-amz-signature"
                    | "x-amz-credential"
                    | "x-amz-security-token"
                    | "api-key"
                    | "awsaccesskeyid"
                    | "session_token"
                    | "x-goog-signature"
            )
        })
    {
        return true;
    }
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            !name.contains('.')
                || ["localhost", "local", "internal", "lan"]
                    .iter()
                    .any(|suffix| name == *suffix || name.ends_with(&format!(".{suffix}")))
        }
        Some(Host::Ipv4(ip)) => blocked_ip(ip.into()),
        Some(Host::Ipv6(ip)) => blocked_ip(ip.into()),
        None => true,
    }
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if [
        "file:/",
        "filesystem:",
        "ftp://",
        "sftp://",
        "smb://",
        "ssh://",
        "data:text/",
        ";base64,",
        "data:image/",
        "data:video/",
        "data:audio/",
        "data:application/",
        "blob:",
        "authorization:",
        "authorization=",
        "bearer ",
        "enc:v1:",
        "-----begin private key",
        "-----begin rsa private key",
        "x-goog-api-key:",
        "x-api-key:",
        "cookie:",
        "\\\\",
        "/etc/passwd",
        "/proc/self/",
        "/users/",
        "/home/",
        "/root/.",
        "/.ssh/",
    ]
    .iter()
    .any(|key| lower.contains(key))
    {
        return true;
    }
    if lower.as_bytes().windows(3).enumerate().any(|(i, w)| {
        w[0].is_ascii_alphabetic()
            && w[1] == b':'
            && matches!(w[2], b'\\' | b'/')
            && (i == 0 || !lower.as_bytes()[i - 1].is_ascii_alphanumeric())
            && lower.as_bytes().get(i + 3) != Some(&b'/')
    }) {
        return true;
    }
    for scheme in ["http://", "https://", "ws://", "wss://"] {
        for (i, _) in lower.match_indices(scheme) {
            let url = lower[i..]
                .split(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '<' | '>' | '"' | '\'' | '，' | '。' | '）' | '(' | ')' | '、'
                        )
                })
                .next()
                .unwrap_or_default();
            if blocked_url(url) {
                return true;
            }
        }
    }
    for word in lower
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '/' | '_' | '-' | '='))
    {
        if word.len() >= 256
            || (word.len() >= 24
                && ["ivborw0kggo", "r0lgod", "/9j/", "uklgr", "jvberi0", "uesdb"]
                    .iter()
                    .any(|prefix| word.starts_with(prefix)))
            || (word.len() >= 16
                && ["sk-", "ghp_", "github_pat_", "sk_live_"]
                    .iter()
                    .any(|p| word.starts_with(p)))
        {
            return true;
        }
    }
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '_' | '-'))
        .collect();
    [
        "apikey",
        "secretkey",
        "accesstoken",
        "refreshtoken",
        "clientsecret",
        "accesskeyid",
        "authorization",
        "sessiontoken",
        "password",
        "privatekey",
        "awssecretaccesskey",
        "xgoogapikey",
        "setcookie",
    ]
    .iter()
    .any(|key| {
        compact
            .match_indices(key)
            .any(|(i, k)| compact[i + k.len()..].starts_with([':', '=']))
    })
}

pub fn validate_message(text: &str) -> Result<()> {
    if text.contains('\0') || sensitive(text) {
        return Err(AppError::bad_request(
            "请移除正文中的内嵌文件、私密链接、文件路径或访问凭据",
        ));
    }
    Ok(())
}

// 只把已保存的内部定位符转换为资源编号。原始 URL 既不请求，也不透传给模型。
fn locator(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let value = if let Some(r) = raw.strip_prefix("resource:") {
        r
    } else {
        let path = raw.split(['?', '#']).next()?;
        let path = path.strip_prefix("/api/resources/")?;
        path.strip_suffix("/file")
            .or_else(|| path.strip_suffix("/content"))?
    };
    id(value).ok()
}

pub(super) fn related<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::Object(fields) => {
            for (field, val) in fields {
                let resource = match (field.as_str(), val.as_str()) {
                    ("resourceId", Some(raw)) => id(raw).ok(),
                    ("storageKey" | "content" | "dataUrl" | "url", Some(raw)) => locator(raw),
                    _ => None,
                };
                if let Some(id) = resource
                    && !out.contains(&id)
                {
                    out.push(id)
                }
                if val.is_object() || val.is_array() {
                    related(val, out)
                }
            }
        }
        Value::Array(values) => {
            for item in values {
                related(item, out)
            }
        }
        _ => {}
    }
}
