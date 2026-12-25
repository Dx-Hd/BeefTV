//! 1:1 复刻原 Go 后端 `backend/internal/channelurl`。
//!
//! 渠道 Base URL 与接口路径拼接的唯一实现：
//! 生成任务和内置助手共用此模块，确保同一渠道在两处拼出完全一致的版本前缀。

const API_PREFIXES: &[&str] = &[
    "/api/plan/v3",
    "/api/v3",
    "/api/v1",
    "/v1beta",
    "/v1",
    "/v2",
    "/v3",
    "/v4",
];

/// 拼出完整请求地址：base_url 或 path 中显式出现的版本前缀优先，
/// 都没有时才补 default_prefix；base_url 已经带上接口路径时不重复拼接。
pub fn join(base_url: &str, path: &str, default_prefix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let trimmed_path = path.trim();
    if trimmed_path.is_empty() {
        return base.to_string();
    }
    let request_path = if trimmed_path.starts_with('/') {
        trimmed_path.to_string()
    } else {
        format!("/{trimmed_path}")
    };

    let request_prefix = request_api_path_prefix(&request_path);
    let base_prefix = base_prefix(base);

    if !request_prefix.is_empty() {
        if base_prefix == request_prefix {
            let suffix = &request_path[request_prefix.len()..];
            return format!("{base}{suffix}");
        }
        let trimmed_base = strip_suffix_ci(base, base_prefix);
        let overlap = matched_request_path_overlap(trimmed_base, &request_path);
        if overlap > 0 {
            return format!(
                "{}{}",
                &trimmed_base[..trimmed_base.len() - overlap],
                request_path
            );
        }
        return format!("{trimmed_base}{request_path}");
    }

    if !base_prefix.is_empty() {
        let overlap = matched_request_path_overlap(base, &request_path);
        if overlap > 0 {
            return format!("{}{}", &base[..base.len() - overlap], request_path);
        }
        return format!("{base}{request_path}");
    }

    let prefixed_path = format!("{default_prefix}{request_path}");
    let overlap_prefixed = matched_request_path_overlap(base, &prefixed_path);
    if overlap_prefixed > 0 {
        return format!("{}{}", &base[..base.len() - overlap_prefixed], prefixed_path);
    }
    let overlap_plain = matched_request_path_overlap(base, &request_path);
    if overlap_plain > 0 {
        return format!("{}{}", &base[..base.len() - overlap_plain], request_path);
    }
    format!("{base}{prefixed_path}")
}

/// 返回 base_url 结尾已经带上的版本前缀，没有时返回空串。
pub fn base_prefix(value: &str) -> &'static str {
    let lower = value.trim_end_matches('/').to_ascii_lowercase();
    for &prefix in API_PREFIXES {
        if lower == prefix || lower.ends_with(prefix) {
            return prefix;
        }
    }
    ""
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> &'a str {
    if suffix.is_empty() || s.len() < suffix.len() {
        return s;
    }
    let split = s.len() - suffix.len();
    if s[split..].eq_ignore_ascii_case(suffix) {
        &s[..split]
    } else {
        s
    }
}

fn matched_request_path_overlap(base: &str, full_request_path: &str) -> usize {
    let path_only = full_request_path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    if path_only.is_empty() || path_only == "/" {
        return 0;
    }
    let lower_base = base.to_ascii_lowercase();
    let lower_path = path_only.to_ascii_lowercase();
    if lower_base.ends_with(&lower_path) {
        return path_only.len();
    }
    let prefix = request_api_path_prefix(&lower_path);
    if !prefix.is_empty() && lower_path.len() > prefix.len() + 1 {
        let rest = &lower_path[prefix.len()..];
        for endpoint in unversioned_endpoint_candidates(rest) {
            let with_prefix = format!("{prefix}{endpoint}");
            if lower_base.ends_with(&with_prefix) {
                return with_prefix.len();
            }
            for &ver_prefix in API_PREFIXES {
                let with_ver = format!("{ver_prefix}{endpoint}");
                if lower_base.ends_with(&with_ver) {
                    return with_ver.len();
                }
            }
            if lower_base.ends_with(&endpoint) {
                return endpoint.len();
            }
        }
    }
    0
}

fn unversioned_endpoint_candidates(rest: &str) -> Vec<String> {
    let mut candidates = Vec::with_capacity(4);
    let mut add_candidate = |p: &str| {
        if p.is_empty() || p == "/" {
            return;
        }
        candidates.push(p.to_string());
        if let Some(slash) = p[1..].find('/')
            && slash > 0
        {
            candidates.push(p[..1 + slash].to_string());
        }
    };
    add_candidate(rest);
    if let Some(stripped) = rest.strip_prefix("/query") {
        add_candidate(stripped);
    }
    candidates
}

fn request_api_path_prefix(value: &str) -> &'static str {
    let lower = value.to_ascii_lowercase();
    for &prefix in API_PREFIXES {
        if lower == prefix
            || lower.starts_with(&format!("{prefix}/"))
            || lower.starts_with(&format!("{prefix}?"))
            || lower.starts_with(&format!("{prefix}#"))
        {
            return prefix;
        }
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_respects_existing_version_prefix() {
        let host = ["https", "://", "mock-provider.invalid"].concat();
        assert_eq!(
            join(&format!("{host}/v1"), "/chat/completions", "/v1"),
            format!("{host}/v1/chat/completions")
        );
        assert_eq!(
            join(&format!("{host}/v1/"), "/v1/chat/completions", "/v1"),
            format!("{host}/v1/chat/completions")
        );
        assert_eq!(
            join(&host, "/chat/completions", "/v1"),
            format!("{host}/v1/chat/completions")
        );
        assert_eq!(
            join(&format!("{host}/api/v3"), "/v1/videos", "/v1"),
            format!("{host}/v1/videos")
        );
        assert_eq!(
            join(
                &format!("{host}/v1/images/generations"),
                "/v1/images/generations",
                "/v1"
            ),
            format!("{host}/v1/images/generations")
        );
    }
}
