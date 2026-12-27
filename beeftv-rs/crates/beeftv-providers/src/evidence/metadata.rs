use super::Call;
use reqwest::{Url, header::HeaderMap};
use serde_json::Value;
use std::{
    collections::HashSet,
    hash::{BuildHasher, RandomState},
};

// An untrusted service may reflect the credential in a normally useful ID.
// Retain only per-call, randomized fingerprints of potential credential
// fragments. Never keep a second copy of credentials, URLs or headers.
#[derive(Default)]
pub(super) struct Filter {
    seed: RandomState,
    lengths: HashSet<usize>,
    blocked: HashSet<u64>,
    deny: bool,
}

impl Filter {
    pub fn new(url: &Url, headers: &HeaderMap) -> Self {
        let mut f = Self::default();
        for (name, value) in headers {
            if matches!(
                name.as_str(),
                "accept"
                    | "content-type"
                    | "accept-encoding"
                    | "user-agent"
                    | "range"
                    | "content-length"
            ) {
                continue;
            }
            if let Ok(raw) = value.to_str() {
                for part in raw.split([' ', ':', ',', ';', '=', '/']) {
                    f.protect(part);
                }
            }
        }
        for segment in url.path().split('/').filter(|s| s.len() >= 8) {
            f.protect(segment)
        }
        for (_, value) in url.query_pairs() {
            f.protect(&value)
        }
        f
    }

    fn protect(&mut self, value: &str) {
        if self.blocked.len() >= 128 {
            self.deny = true;
            return;
        }
        if !value.is_empty() && value.len() <= 96 {
            self.lengths.insert(value.len());
            self.blocked.insert(self.seed.hash_one(value.as_bytes()));
        }
    }

    fn safe(&self, text: &str, code: bool) -> bool {
        if self.deny
            || !(1..=96).contains(&text.len())
            || !text.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') || (code && b == b'.')
            })
            || !text.as_bytes()[0].is_ascii_alphanumeric()
        {
            return false;
        }
        let lower = text.to_ascii_lowercase();
        if lower.starts_with("sk-")
            || lower.starts_with("sk_")
            || [
                "secret",
                "password",
                "passwd",
                "bearer",
                "cookie",
                "authorization",
                "signature",
                "credential",
                "token",
                "ticket",
                "apikey",
                "api_key",
                "api-key",
                "accesskey",
                "sessionid",
                "private",
                "-sk-",
                "_sk_",
                "ghp_",
                "github_pat_",
                "x-amz-",
                "xoxb-",
                "akia",
                "akid",
                "eyj",
            ]
            .iter()
            .any(|bad| lower.contains(bad))
        {
            return false;
        }
        for &len in &self.lengths {
            if len < 5 && len != text.len() {
                continue;
            }
            if text
                .as_bytes()
                .windows(len)
                .any(|chunk| self.blocked.contains(&self.seed.hash_one(chunk)))
            {
                return false;
            }
        }
        true
    }

    pub fn headers(&self, headers: &HeaderMap, call: &mut Call) {
        for name in [
            "x-request-id",
            "request-id",
            "x-correlation-id",
            "x-trace-id",
            "x-amzn-requestid",
            "x-ms-request-id",
            "x-goog-request-id",
            "x-tt-logid",
            "x-bce-request-id",
        ] {
            if let Some(id) = headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|s| self.safe(s, false))
            {
                call.response_id = id.to_owned();
                break;
            }
        }
    }

    pub fn fields(&self, v: &Value, call: &mut Call) {
        if !v.is_object() {
            return;
        }
        if call.response_id.is_empty() {
            for key in [
                "request_id",
                "requestId",
                "RequestId",
                "response_id",
                "responseId",
                "task_id",
                "taskId",
                "id",
            ] {
                if let Some(id) = v[key].as_str().filter(|id| self.safe(id, false)) {
                    call.response_id = id.to_owned();
                    break;
                }
            }
        }
        for usage in [&v["usage"], &v["usageMetadata"]] {
            if usage.is_object() {
                tokens(usage, call)
            }
        }
        let failed = v["success"] == false
            || matches!(
                v["status"].as_str(),
                Some("failed" | "error" | "cancelled" | "expired")
            )
            || matches!(
                v["type"].as_str(),
                Some("error" | "response.failed" | "response.incomplete" | "response.cancelled")
            )
            || v["error"].is_object()
            || v["error"].as_str().is_some_and(|s| !s.is_empty())
            || v["Error"].is_object();
        let code = [
            &v["error"]["code"],
            &v["Error"]["Code"],
            &v["errorCode"],
            &v["error_code"],
            &v["code"],
            &v["error"]["type"],
        ]
        .into_iter()
        .find(|value| {
            !value.is_null()
                && !matches!(value.as_i64(), Some(0 | 200))
                && !matches!(
                    value.as_str(),
                    Some("" | "0" | "200" | "OK" | "ok" | "success" | "SUCCESS")
                )
        });
        if let Some(code) = code.and_then(|c| {
            if let Some(n) = c
                .as_i64()
                .filter(|n| (-999_999_999..=999_999_999).contains(n))
            {
                let text = n.to_string();
                return self
                    .safe(text.trim_start_matches('-'), true)
                    .then_some(text);
            }
            c.as_str()
                .filter(|s| s.len() <= 64 && self.safe(s, true))
                .map(str::to_owned)
        }) {
            call.error_code = code;
        } else if (failed || code.is_some()) && call.error_code.is_empty() {
            call.error_code = "upstream_rejected".into();
        }
    }
}

fn tokens(usage: &Value, call: &mut Call) {
    let number = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| usage.pointer(name)?.as_i64().filter(|n| *n >= 0))
    };
    if let Some(n) = number(&["/input_tokens", "/prompt_tokens", "/promptTokenCount"]) {
        call.input_tokens = Some(n)
    }
    if let Some(n) = number(&[
        "/output_tokens",
        "/completion_tokens",
        "/candidatesTokenCount",
    ]) {
        call.output_tokens = Some(n)
    }
    if let Some(n) = number(&[
        "/input_tokens_details/cached_tokens",
        "/input_tokens_details/cache_read_input_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/prompt_tokens_details/cache_read_input_tokens",
        "/cached_tokens",
        "/cache_read_input_tokens",
        "/prompt_cache_hit_tokens",
        "/cachedContentTokenCount",
    ]) {
        call.cached_tokens = Some(n)
    }
}
