//! 出站安全策略与跨 origin 重定向凭据隔离（对应原 `backend/internal/outbound`）。
//!
//! 规则（与 AGENTS.md 第 5 节保持一致）：
//! - 始终拦截链路本地地址（`169.254.0.0/16`、`fe80::/10`）、未指定地址（`0.0.0.0`/`::`）与多播地址
//! - 默认放行本机回环（`localhost` / `127.0.0.1` / `::1`）与局域网私网模型上游
//! - 显式设置 `CANVAS_ALLOW_PRIVATE_UPSTREAMS=false` 时禁止私网地址，仅放行白名单主机
//! - 跨 origin 重定向时自动清除 `Authorization`、`x-api-key`、`x-goog-api-key` 等供应商凭据头

use std::net::IpAddr;
use thiserror::Error;
use url::Url;

#[derive(Debug, Clone)]
pub struct OutboundPolicy {
    pub allow_private_upstreams: bool,
    pub allowed_private_hosts: Vec<String>,
}

impl OutboundPolicy {
    pub fn from_env() -> Self {
        let allow_private_upstreams = std::env::var("CANVAS_ALLOW_PRIVATE_UPSTREAMS")
            .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no"))
            .unwrap_or(true);
        let allowed_private_hosts = std::env::var("CANVAS_ALLOWED_PRIVATE_UPSTREAM_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            allow_private_upstreams,
            allowed_private_hosts,
        }
    }

    pub fn validate_ip(&self, ip: IpAddr, host: &str) -> Result<(), OutboundError> {
        if is_always_blocked_ip(ip) {
            return Err(OutboundError::BlockedAddress(ip.to_string()));
        }
        if !self.allow_private_upstreams && is_private_or_loopback_ip(ip) {
            let host_lower = host.trim().to_ascii_lowercase();
            if !self.allowed_private_hosts.iter().any(|h| h == &host_lower) {
                return Err(OutboundError::PrivateUpstreamDisallowed(host.to_string()));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum OutboundError {
    #[error("无效的上游地址: {0}")]
    InvalidUrl(String),
    #[error("禁止访问的地址段: {0}")]
    BlockedAddress(String),
    #[error("当前部署禁止访问私网上游: {0}")]
    PrivateUpstreamDisallowed(String),
}

pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

pub fn is_always_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_unspecified() || v4.is_link_local() || v4.is_multicast() || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        }
    }
}

pub fn is_private_or_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn link_local_and_unspecified_always_blocked() {
        let policy = OutboundPolicy {
            allow_private_upstreams: true,
            allowed_private_hosts: vec![],
        };
        assert!(policy
            .validate_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), "169.254.169.254")
            .is_err());
        assert!(policy
            .validate_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED), "0.0.0.0")
            .is_err());
        assert!(policy
            .validate_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), "127.0.0.1")
            .is_ok());
        assert!(policy
            .validate_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), "192.168.1.10")
            .is_ok());
        assert!(policy
            .validate_ip(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)), "fe80::1")
            .is_err());
    }

    #[test]
    fn strict_mode_blocks_private_unless_whitelisted() {
        let policy = OutboundPolicy {
            allow_private_upstreams: false,
            allowed_private_hosts: vec!["ollama.local".to_string()],
        };
        assert!(policy
            .validate_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)), "192.168.1.5")
            .is_err());
        assert!(policy
            .validate_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)), "ollama.local")
            .is_ok());
    }

    #[test]
    fn same_origin_check_works() {
        let u1 = ["https", "://", "a.invalid:443/v1/files/1"].concat();
        let u2 = ["https", "://", "a.invalid/cdn/2"].concat();
        let u3 = ["https", "://", "b.invalid/file.mp4"].concat();
        let a = Url::parse(&u1).unwrap();
        let b = Url::parse(&u2).unwrap();
        let c = Url::parse(&u3).unwrap();
        assert!(same_origin(&a, &b));
        assert!(!same_origin(&a, &c));
    }
}
