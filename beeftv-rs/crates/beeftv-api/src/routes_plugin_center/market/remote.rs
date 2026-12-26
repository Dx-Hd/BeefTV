use super::*;
use beeftv_providers::outbound::OutboundPolicy;
use reqwest::{Client, redirect::Policy};
use std::{net::SocketAddr, time::Duration};
use tokio::time::timeout;
use url::Url;

pub(super) const MIRROR: &str = "https://registry.npmmirror.com";
pub(super) const NPM: &str = "https://registry.npmjs.org";
const OFFICIAL: &str =
    "https://raw.githubusercontent.com/Sunnyender-org/beeftv-plugins/main/registry.json";
const CDN: &str = "https://cdn.jsdelivr.net/gh/Sunnyender-org/beeftv-plugins@main/registry.json";
const HOSTS: &[&str] = &[
    "registry.npmjs.org",
    "registry.npmmirror.com",
    "cdn.npmmirror.com",
    "cdn.jsdelivr.net",
    "raw.githubusercontent.com",
    "github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

pub(in super::super) struct SourceRegistry {
    pub(super) base: String,
    pub(super) custom: Option<Url>,
    curated: Option<Url>,
}

fn configured(name: &str) -> Result<Option<Url>> {
    let Some(raw) = std::env::var(name).ok().filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let url = Url::parse(&raw).map_err(|_| source_invalid())?;
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback(&url))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.has_host()
    {
        return Err(source_invalid());
    }
    Ok(Some(url))
}

fn loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

impl SourceRegistry {
    pub(in super::super) fn new(requested: &str) -> Result<Self> {
        let custom = configured("CANVAS_PLUGIN_NPM_REGISTRY")?;
        let curated = configured("CANVAS_PLUGIN_CURATED_URL")?;
        let requested = requested.trim().trim_end_matches('/');
        let default = custom
            .as_ref()
            .map(|v| v.as_str().trim_end_matches('/'))
            .unwrap_or(MIRROR);
        let base = match requested {
            "" => default,
            v if v == default || matches!(v, MIRROR | NPM) => v,
            _ => {
                return Err(err(
                    400,
                    "plugin_registry_unsupported",
                    "仅支持 npmjs、npmmirror 和宿主配置的插件源",
                ));
            }
        }
        .to_owned();
        Ok(Self {
            base,
            custom,
            curated,
        })
    }

    fn trusted(&self, url: &Url) -> Result<bool> {
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err(source_invalid());
        }
        let configured = self
            .custom
            .iter()
            .chain(self.curated.iter())
            .any(|u| u.origin() == url.origin());
        let public = url.scheme() == "https"
            && url.port().is_none()
            && url.host_str().is_some_and(|host| HOSTS.contains(&host));
        if !configured && !public {
            return Err(source_invalid());
        }
        Ok(configured && loopback(url))
    }

    // 逐跳复核域名、DNS 与 IP，不使用模型渠道的私网放行规则，也不转发 Cookie。
    async fn get(&self, mut url: Url, max: usize) -> Result<Vec<u8>> {
        for _ in 0..=5 {
            let local = self.trusted(&url)?;
            let host = url.host_str().ok_or_else(source_invalid)?;
            let port = url.port_or_known_default().ok_or_else(source_invalid)?;
            let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| unavailable())?
                .collect();
            let policy = OutboundPolicy {
                allow_private_upstreams: false,
                allowed_private_hosts: vec![],
            };
            if addresses.is_empty()
                || addresses.iter().any(|a| {
                    if local {
                        !a.ip().is_loopback()
                    } else {
                        policy.validate_ip(a.ip(), host).is_err()
                    }
                })
            {
                return Err(source_invalid());
            }
            let client = Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .resolve_to_addrs(host, &addresses)
                .build()
                .map_err(|_| unavailable())?;
            let mut resp = client
                .get(url.clone())
                .header("User-Agent", "BeefTV")
                .send()
                .await
                .map_err(|_| unavailable())?;
            if resp.status().is_redirection() {
                let value = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(unavailable)?;
                let next = url.join(value).map_err(|_| source_invalid())?;
                if !local && self.trusted(&next)? {
                    return Err(source_invalid());
                }
                url = next;
                continue;
            }
            if !resp.status().is_success() || resp.content_length().is_some_and(|v| v > max as u64)
            {
                return Err(unavailable());
            }
            let mut data = vec![];
            while let Some(bytes) = resp.chunk().await.map_err(|_| unavailable())? {
                if data.len().saturating_add(bytes.len()) > max {
                    return Err(unavailable());
                }
                data.extend_from_slice(&bytes);
            }
            return Ok(data);
        }
        Err(unavailable())
    }
    pub(super) async fn bytes(&self, raw: &str, max: usize, seconds: u64) -> Result<Vec<u8>> {
        let url = Url::parse(raw).map_err(|_| source_invalid())?;
        timeout(Duration::from_secs(seconds), self.get(url, max))
            .await
            .map_err(|_| unavailable())?
    }
    pub(super) async fn json(&self, raw: &str) -> Result<Value> {
        let bytes = self.bytes(raw, 4 << 20, 4).await?;
        if !beeftv_providers::client::validate_json_keys(&bytes) {
            return Err(unavailable());
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }
    pub(super) fn registries(&self) -> Vec<&str> {
        match self.base.as_str() {
            MIRROR => vec![MIRROR, NPM],
            NPM => vec![NPM, MIRROR],
            _ => vec![&self.base],
        }
    }
    pub(super) async fn npm(&self, name: &str, version: &str) -> Result<Value> {
        let name = name.replace('/', "%2f");
        let version = if version.is_empty() {
            "latest"
        } else {
            version
        };
        for base in self.registries() {
            if let Ok(meta) = self.json(&format!("{base}/{name}/{version}")).await {
                return Ok(meta);
            }
        }
        Err(unavailable())
    }

    pub(super) async fn curated(&self, s: &AppState, cached: bool) -> Result<Value> {
        let dir = snapshot::directory(s.db.data_dir(), "plugins")?;
        let file = "market-registry-cache.json";
        if !cached {
            let sources = if let Some(custom) = &self.curated {
                vec![custom.as_str()]
            } else if self.base == MIRROR {
                vec![CDN, OFFICIAL]
            } else {
                vec![OFFICIAL, CDN]
            };
            for src in sources {
                if let Ok(raw) = self.json(src).await
                    && raw["plugins"].is_array()
                {
                    let stage = dir.join(format!(".market-{}", uuid::Uuid::new_v4()));
                    if std::fs::write(&stage, raw.to_string()).is_ok()
                        && std::fs::rename(&stage, dir.join(file)).is_err()
                    {
                        let _ = std::fs::remove_file(&stage);
                    }
                    return Ok(raw);
                }
            }
        }
        for (root, file) in [
            (dir, file),
            (bundled(s).join("beeftv-plugin-market"), "registry.json"),
        ] {
            if let Ok(bytes) = archive::read(&root, file, 4 << 20)
                && let Ok(raw) = serde_json::from_slice::<Value>(&bytes)
                && raw["plugins"].is_array()
            {
                return Ok(raw);
            }
        }
        Err(unavailable())
    }
}
