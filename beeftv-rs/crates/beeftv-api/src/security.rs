//! 公网小团队安全策略、固定窗口限流器与全站会话鉴权中间件。
//!
//! - 默认 `require_auth = false`、`registration_enabled = true`（兼容本地单人开发与单元测试）
//! - 生产 VPS 通过 `CANVAS_REQUIRE_AUTH=true`、`CANVAS_REGISTRATION_ENABLED=false` 开启保护
//! - `/api/ai/custom` 单独从 Cookie `dxtv_team_session` 或 `X-BeefTV-Session` 识别团队会话，
//!   绝不与转发上游模型密钥的 `Authorization: Bearer <providerKey>` 冲突

use crate::AppState;
use axum::{extract::Request, http::{header, HeaderMap, Method}};
use beeftv_core::AppError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const TEAM_SESSION_COOKIE: &str = "dxtv_team_session";
pub const SESSION_HEADER_NAME: &str = "x-beeftv-session";

#[derive(Debug, Clone)]
pub struct SecurityConfig {
    pub require_auth: bool,
    pub registration_enabled: bool,
    pub relay_rpm: u32,
    pub upload_rpm: u32,
    pub login_rpm: u32,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            require_auth: false,
            registration_enabled: true,
            relay_rpm: 120,
            upload_rpm: 60,
            login_rpm: 30,
        }
    }
}

impl SecurityConfig {
    pub fn from_env() -> Self {
        let require_auth = env_bool("CANVAS_REQUIRE_AUTH", false);
        let disable_open_register = env_bool("CANVAS_DISABLE_OPEN_REGISTER", false);
        let registration_enabled = if disable_open_register {
            false
        } else {
            env_bool("CANVAS_REGISTRATION_ENABLED", true)
        };
        Self {
            require_auth,
            registration_enabled,
            relay_rpm: env_u32("CANVAS_RATE_LIMIT_RELAY_RPM", 120),
            upload_rpm: env_u32("CANVAS_RATE_LIMIT_UPLOAD_RPM", 60),
            login_rpm: env_u32("CANVAS_RATE_LIMIT_LOGIN_RPM", 30),
        }
    }
}

fn env_bool(name: &str, default: bool) -> bool {
    let Ok(val) = std::env::var(name) else {
        return default;
    };
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

fn env_u32(name: &str, default: u32) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(default)
}

#[derive(Clone, Default)]
pub struct RateLimiter {
    buckets: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 固定 1 分钟窗口限流；返回 `true` 表示放行，`false` 表示触发 429。
    pub fn check(&self, key: &str, limit_per_min: u32) -> bool {
        if limit_per_min == 0 {
            return true;
        }
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let Ok(mut map) = self.buckets.lock() else {
            return true;
        };
        if map.len() > 2048 {
            map.retain(|_, (start, _)| now.duration_since(*start) < window);
        }
        let entry = map.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= window {
            *entry = (now, 1);
            return true;
        }
        if entry.1 >= limit_per_min {
            return false;
        }
        entry.1 += 1;
        true
    }
}

pub(crate) fn explicit_session(headers: &HeaderMap, allow_bearer: bool) -> Option<&str> {
    if allow_bearer
        && let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ").map(str::trim)
        && !token.is_empty()
    {
        return Some(token);
    }
    headers
        .get(SESSION_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn extract_session_token(headers: &HeaderMap, allow_bearer: bool) -> Option<String> {
    if let Some(val) = explicit_session(headers, allow_bearer) {
        return Some(val.to_string());
    }
    let cookie_hdr = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in cookie_hdr.split(';') {
        let trimmed = pair.trim();
        if let Some(val) = trimmed.strip_prefix(&format!("{TEAM_SESSION_COOKIE}="))
            && !val.trim().is_empty()
        {
            return Some(val.trim().to_string());
        }
    }
    None
}

fn client_key_from_headers(headers: &HeaderMap) -> String {
    if let Some(fwd) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return fwd.to_string();
    }
    if let Some(real_ip) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return real_ip.to_string();
    }
    "local".to_string()
}

pub(crate) fn public_appearance_asset(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
        && path.strip_prefix("/public/appearance/assets/").is_some_and(|slot|
            beeftv_db::repo_features::SLOTS.iter().any(|(name, _)| *name == slot))
}

pub(crate) fn is_public_api_path(method: &Method, norm: &str) -> bool {
    if public_appearance_asset(method, norm)
        || (matches!(*method, Method::GET | Method::HEAD) && norm == "/public/appearance") {
        return true;
    }
    if method == Method::OPTIONS {
        return true;
    }
    if method == Method::GET
        && matches!(norm.split('/').collect::<Vec<_>>().as_slice(), ["", "resources", id, "ark-source"] if !id.is_empty())
    {
        // 短时取件由处理器核对绑定的账号、资源和限次票据。
        return true;
    }
    matches!(
        (method, norm),
        (&Method::GET | &Method::HEAD, "/health" | "/health/live" | "/health/ready" | "/health/startup" | "/system/version" | "/openapi.yaml")
            | (&Method::POST, "/team/register")
            | (&Method::POST, "/team/account/login")
            | (&Method::POST, "/team/account/logout")
            | (&Method::POST, "/team/login")
            | (&Method::POST, "/team/join")
            | (&Method::POST, "/team/logout")
    )
}

pub(crate) fn check_rate(state: &AppState, req: &Request, norm: &str) -> Result<(), AppError> {
    let method = req.method();
    let client_ip = client_key_from_headers(req.headers());
    let wallet_rate = match (method, norm) {
        (&Method::GET, "/beeftv/connection/topup/info")
        | (&Method::POST, "/beeftv/connection/topup/reconcile") => Some(60),
        (&Method::POST, "/beeftv/connection/topup/checkout") => Some(20),
        (&Method::GET, "/beeftv/connection") if req.uri().query().is_some_and(|query| {
            url::form_urlencoded::parse(query.as_bytes()).any(|(k, v)| k == "refresh" && v == "1")
        }) => Some(30),
        _ => None,
    };
    if let Some(rate) = wallet_rate
        && !state.rate_limiter.check(&format!("wallet:{norm}:{client_ip}"), rate)
    {
        return Err(AppError::new(429, "账户请求过于频繁，请稍后重试"));
    }

    // 即使在本地模式也对高频入口做宽松限流保护
    if method == Method::POST
        && matches!(norm, "/team/account/login" | "/team/login" | "/team/join")
    {
        let bucket = format!("login:{client_ip}");
        if !state.rate_limiter.check(&bucket, state.security.login_rpm) {
            return Err(AppError::new(429, "登录请求过于频繁，请稍后重试"));
        }
    } else if norm == "/ai/custom" {
        let bucket = format!("relay:{client_ip}");
        if !state.rate_limiter.check(&bucket, state.security.relay_rpm) {
            return Err(AppError::new(429, "中转请求过于频繁，请稍后重试"));
        }
    // A chunk belongs to an authorized, size-reserved session. Counting each
    // 8 MiB chunk as a new upload would interrupt one large file mid-transfer.
    } else if method == Method::POST
        && (matches!(norm, "/resources" | "/resources/upload" | "/resources/import" | "/team/resources" | "/resources/uploads")
            || (norm.starts_with("/resources/") && norm.ends_with("/playback")))
    {
        let bucket = format!("upload:{client_ip}");
        if !state.rate_limiter.check(&bucket, state.security.upload_rpm) {
            return Err(AppError::new(429, "上传请求过于频繁，请稍后重试"));
        }
    }
    Ok(())
}
