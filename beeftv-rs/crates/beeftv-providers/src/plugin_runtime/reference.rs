//! 同时服务于受理和实际提交。声明来自已启用的协议，不接受任务中伪造的插件元数据。
use super::PluginRegistry;
use crate::ark_private_assets;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaTransport {
    #[default]
    #[serde(alias = "")]
    Auto,
    Inline,
    Url,
    Link,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Declaration {
    #[serde(alias = "requiresPublicMediaURLs")]
    requires_public_media_urls: bool,
    media_transport: BTreeMap<String, MediaTransport>,
    media_upload: Option<Value>,
}

pub struct ReferenceContract {
    declaration: Declaration,
    pub byteplus: bool,
    pub ark: bool,
    mask_bytes: bool,
    keep_local: bool,
}
impl PluginRegistry {
    pub fn reference_contract(
        &self,
        protocol: &str,
        base: &str,
    ) -> Result<ReferenceContract, &'static str> {
        let plugin = self.get(protocol);
        let id = plugin
            .as_ref()
            .map(|p| p.manifest.id.as_str())
            .unwrap_or(protocol);
        // raw_manifest 保留整个包。同一包可以为不同协议声明各自不同的传输要求。
        let spec = plugin
            .as_ref()
            .and_then(|p| p.raw_manifest.as_ref())
            .and_then(|v| v.pointer("/contributes/providers"))
            .and_then(Value::as_array)
            .and_then(|providers| providers.iter().find(|p| p["id"] == id));
        let mut declaration = if let Some(doc) = spec {
            serde_json::from_value::<Declaration>(doc.clone())
                .map_err(|_| "协议的参考素材传输声明无效")?
        } else {
            Declaration {
                requires_public_media_urls: matches!(
                    id,
                    "newapi" | "newapi-channel-2" | "minimax-video"
                ),
                ..Default::default()
            }
        };
        let ark = ark_private_assets::video(id, base);
        if ark || id == "newapi-channel-1" {
            declaration.requires_public_media_urls = false;
        }
        let byteplus = ark
            && Url::parse(base).is_ok_and(|url| {
                let host = url.host_str().unwrap_or_default().trim_end_matches('.');
                host.starts_with("ark.")
                    && (host.ends_with(".bytepluses.com") || host.ends_with(".byteplusapi.com"))
            });
        Ok(ReferenceContract {
            byteplus,
            ark,
            mask_bytes: matches!(id, "openai-image" | "openai-images"),
            keep_local: id == "full-video" || declaration.media_upload.is_some(),
            declaration,
        })
    }
}

impl ReferenceContract {
    pub fn transport(
        &self,
        kind: &str,
        mask: bool,
        editing: bool,
        selected: MediaTransport,
    ) -> MediaTransport {
        if (self.keep_local && selected == MediaTransport::Auto) || (mask && self.mask_bytes) {
            return MediaTransport::Inline;
        }
        let mut mode = selected;
        if mode == MediaTransport::Auto {
            mode = self
                .declaration
                .media_transport
                .get(kind)
                .copied()
                .unwrap_or_default();
        }
        if self.byteplus && kind == "video" && mode != MediaTransport::Link {
            return MediaTransport::Url;
        }
        if mode == MediaTransport::Auto && self.declaration.requires_public_media_urls && !editing {
            return MediaTransport::Url;
        }
        mode
    }
}
