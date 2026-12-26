//! 公网小团队安全策略、固定窗口限流器与全站会话鉴权中间件。
//!
//! - 默认 `require_auth = false`、`registration_enabled = true`（兼容本地单人开发与单元测试）
//! - 生产 VPS 通过 `CANVAS_REQUIRE_AUTH=true`、`CANVAS_REGISTRATION_ENABLED=false` 开启保护
//! - `/api/ai/custom` 单独从 Cookie `dxtv_team_session` 或 `X-BeefTV-Session` 识别团队会话，
//!   绝不与转发上游模型密钥的 `Authorization: Bearer <providerKey>` 冲突

use crate::AppState;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use beeftv_core::{password, AppError};
use beeftv_db::repo;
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

pub fn extract_cookie_or_custom_session(headers: &HeaderMap) -> Option<String> {
    if let Some(val) = headers
        .get(SESSION_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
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

pub fn extract_session_token(headers: &HeaderMap, allow_bearer: bool) -> Option<String> {
    if allow_bearer
        && let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ").map(str::trim)
        && !token.is_empty()
    {
        return Some(token.to_string());
    }
    extract_cookie_or_custom_session(headers)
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

fn is_public_api_path(method: &Method, path: &str) -> bool {
    if method == Method::OPTIONS {
        return true;
    }
    // Nested router strips `/api` prefix in some layers; match both forms safely.
    let norm = path.strip_prefix("/api").unwrap_or(path);
    matches!(
        (method, norm),
        (&Method::GET, "/health")
            | (&Method::GET, "/openapi.yaml")
            | (&Method::POST, "/team/register")
            | (&Method::POST, "/team/account/login")
            | (&Method::POST, "/team/account/logout")
            | (&Method::POST, "/team/login")
            | (&Method::POST, "/team/join")
            | (&Method::POST, "/team/logout")
    )
}

/// 校验浏览器请求是否携带数据库中有效（未过期且账号启用）的团队会话 Cookie / Header。
pub async fn has_valid_team_session(db: &beeftv_db::Database, headers: &HeaderMap) -> bool {
    let Some(token) = extract_cookie_or_custom_session(headers) else {
        return false;
    };
    let secret_hash = password::sha256_hex(&token);
    repo::resolve_team_user_by_session_hash(db.pool(), &secret_hash)
        .await
        .ok()
        .flatten()
        .is_some()
}

fn error_response(err: AppError) -> Response {
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(err.to_envelope())).into_response()
}

/// 公网团队鉴权与基础限流中间件。
pub async fn require_team_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let norm = path.strip_prefix("/api").unwrap_or(&path);
    let client_ip = client_key_from_headers(req.headers());

    // 即使在本地模式也对高频入口做宽松限流保护
    if method == Method::POST
        && matches!(norm, "/team/account/login" | "/team/login" | "/team/join")
    {
        let bucket = format!("login:{client_ip}");
        if !state.rate_limiter.check(&bucket, state.security.login_rpm) {
            return error_response(AppError::new(429, "登录请求过于频繁，请稍后重试"));
        }
    } else if norm == "/ai/custom" {
        let bucket = format!("relay:{client_ip}");
        if !state.rate_limiter.check(&bucket, state.security.relay_rpm) {
            return error_response(AppError::new(429, "中转请求过于频繁，请稍后重试"));
        }
    } else if (method == Method::POST && matches!(norm, "/resources" | "/resources/upload" | "/team/resources"))
        || ((method == Method::POST || method == Method::PUT)
            && norm.starts_with("/resources/uploads"))
    {
        let bucket = format!("upload:{client_ip}");
        if !state.rate_limiter.check(&bucket, state.security.upload_rpm) {
            return error_response(AppError::new(429, "上传请求过于频繁，请稍后重试"));
        }
    }

    if !state.security.require_auth || is_public_api_path(&method, &path) {
        return next.run(req).await;
    }

    // /api/ai/custom 的 Authorization 头承载上游渠道密钥，不能当成登录会话 token
    let allow_bearer = norm != "/ai/custom";
    let Some(token) = extract_session_token(req.headers(), allow_bearer) else {
        return error_response(AppError::unauthorized("请先登录团队账号"));
    };
    let secret_hash = password::sha256_hex(&token);
    if norm.starts_with("/team/")
        && !norm.starts_with("/team/account/")
        && !norm.starts_with("/team/teams")
    {
        return match repo::resolve_member_session(state.db.pool(), &state.workspace_id, &secret_hash).await {
            Ok(Some(_)) => next.run(req).await,
            Ok(None) => error_response(AppError::unauthorized("请重新进入团队")),
            Err(err) => error_response(AppError::internal(err)),
        };
    }
    let authed = repo::resolve_team_user_by_session_hash(state.db.pool(), &secret_hash)
        .await
        .ok()
        .flatten();
    if authed.is_none() {
        return error_response(AppError::unauthorized("登录会话无效或已过期"));
    }

    next.run(req).await
}
