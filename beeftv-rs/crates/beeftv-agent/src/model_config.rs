//! 从本地工作区 `data_dir/model-config.json` 解析用户配置的文本模型及渠道凭据。
//!
//! 安全约束：
//! - 绝不硬编码任何模型名、厂商名或密钥；
//! - `ResolvedTextModel` 自定义 `Debug` 强制脱敏 `api_key`，避免任何日志/错误输出泄露密钥。

use beeftv_core::crypto;
use serde::Serialize;
use serde_json::Value;
use std::fmt;
use std::path::Path;

#[derive(Clone)]
pub struct ResolvedTextModel {
    pub model: String,
    pub protocol: &'static str,
    pub channel_id: String,
    pub channel_name: String,
    pub base_url: String,
    pub api_key: String,
}

impl fmt::Debug for ResolvedTextModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedTextModel")
            .field("model", &self.model)
            .field("channel_id", &self.channel_id)
            .field("channel_name", &self.channel_name)
            .field("base_url", &self.base_url)
            .field("has_api_key", &(!self.api_key.is_empty()))
            .finish()
    }
}

impl ResolvedTextModel {
    pub fn to_status(&self) -> AssistantModelStatus {
        AssistantModelStatus {
            id: self.model.clone(),
            channel_id: self.channel_id.clone(),
            channel_name: self.channel_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AssistantModelStatus {
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
}

#[derive(Debug, Clone)]
pub enum ModelResolveError {
    NotConfigured(String),
    CredentialError(String),
}

impl ModelResolveError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NotConfigured(_) => "model_not_configured",
            Self::CredentialError(_) => "credential_missing",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotConfigured(msg) | Self::CredentialError(msg) => msg,
        }
    }
}

fn split_channel_and_model(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim();
    if let Some((ch, model)) = trimmed.split_once("::") {
        let ch_trim = ch.trim();
        let m_trim = model.trim();
        (
            (!ch_trim.is_empty()).then(|| ch_trim.to_string()),
            m_trim.to_string(),
        )
    } else {
        (None, trimmed.to_string())
    }
}

fn str_field<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn channel_enabled(ch: &Value) -> bool {
    ch.get("enabled").and_then(Value::as_bool).unwrap_or(true)
}

fn channel_matches_id(ch: &Value, target_id: &str) -> bool {
    if ch.get("id").and_then(Value::as_str).map(str::trim) == Some(target_id) {
        return true;
    }
    ch.get("legacyIds")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|item| item.as_str().map(str::trim) == Some(target_id))
        })
}

fn channel_has_model(ch: &Value, model_name: &str) -> bool {
    let in_models = ch
        .get("models")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|m| m.as_str().map(str::trim) == Some(model_name))
        });
    if in_models {
        return true;
    }
    ch.get("modelProfiles")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|p| p.get("model").and_then(Value::as_str).map(str::trim) == Some(model_name))
        })
}

fn channel_first_text_model(ch: &Value) -> Option<String> {
    if let Some(profiles) = ch.get("modelProfiles").and_then(Value::as_array)
        && !profiles.is_empty()
    {
        return profiles.iter().find_map(|p| {
            let cap = p.get("capability").and_then(Value::as_str).map(str::trim);
            let model = p
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            (cap == Some("text")).then(|| model.to_string())
        });
    }
    ch.get("models").and_then(Value::as_array).and_then(|arr| {
        arr.iter()
            .filter_map(|m| m.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .next()
            .map(ToOwned::to_owned)
    })
}

fn decrypt_api_key(
    data_dir: &Path,
    obj: &serde_json::Map<String, Value>,
) -> Result<String, ModelResolveError> {
    if let Some(enc) = str_field(obj, "apiKeyEncrypted") {
        return crypto::decrypt(data_dir, enc).map_err(|_| {
            ModelResolveError::CredentialError(
                "文本渠道密钥解密失败，请检查工作区 .settings-key 或重新保存渠道配置".to_string(),
            )
        });
    }
    Ok(str_field(obj, "apiKey").unwrap_or("").to_string())
}

fn protocol(
    profile: Option<&Value>,
    fallback: Option<&str>,
) -> Result<&'static str, ModelResolveError> {
    if let Some(p) = profile
        && (p["enabled"] == false
            || p["available"] == false
            || p["capability"]
                .as_str()
                .is_some_and(|kind| !kind.is_empty() && kind != "text"))
    {
        return Err(ModelResolveError::NotConfigured(
            "此模型没有可用的文本能力".into(),
        ));
    }
    let configured = profile
        .and_then(|p| p["protocol"].as_str())
        .filter(|p| !p.is_empty())
        .or(fallback)
        .unwrap_or("chat-completion");
    match configured.trim().to_ascii_lowercase().as_str() {
        "chat-completion" | "openai" | "openai-chat" | "openai-compatible" | "chat-completions" => {
            Ok("chat-completion")
        }
        "openai-response" | "responses" => Ok("openai-response"),
        "claude-api" | "anthropic" | "claude" => Ok("claude-api"),
        _ => Err(ModelResolveError::NotConfigured(
            "此文本协议不支持助手工具，请重新选择模型".into(),
        )),
    }
}

fn resolve_from_config_value(
    data_dir: &Path,
    root: &Value,
) -> Result<ResolvedTextModel, ModelResolveError> {
    let cfg = root.get("config").filter(|v| v.is_object()).unwrap_or(root);
    let Some(cfg_obj) = cfg.as_object() else {
        return Err(ModelResolveError::NotConfigured(
            "未配置文本模型，请先在模型设置中配置文本渠道与模型".to_string(),
        ));
    };

    let active_channel_id = str_field(cfg_obj, "activeChannelId");
    let raw_model_key = str_field(cfg_obj, "assistantModel")
        .or_else(|| str_field(cfg_obj, "textModel"))
        .or_else(|| str_field(cfg_obj, "model"))
        .or_else(|| str_field(cfg_obj, "activeModelId"))
        .unwrap_or("");

    let (explicit_channel_id, clean_model) = split_channel_and_model(raw_model_key);
    if explicit_channel_id.as_deref() == Some("beeftv")
        || (explicit_channel_id.is_none()
            && active_channel_id == Some("beeftv")
            && !clean_model.is_empty())
    {
        let (key, catalog) = beeftv_core::connection::authorized_catalog(data_dir)
            .map_err(|e| ModelResolveError::CredentialError(e.public_message().into()))?
            .ok_or_else(|| {
                ModelResolveError::CredentialError("请连接个人官方算力并刷新模型目录".into())
            })?;
        let profile = catalog["models"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|p| p["id"] == clean_model && p["capability"] == "text")
            })
            .ok_or_else(|| {
                ModelResolveError::NotConfigured("所选助手模型不在当前个人连接的文本目录".into())
            })?;
        return Ok(ResolvedTextModel {
            protocol: protocol(Some(profile), None)?,
            model: clean_model,
            channel_id: "beeftv".into(),
            channel_name: "BeefTV 官方算力".into(),
            base_url: format!("{}/v1", key.base_url.trim_end_matches('/')),
            api_key: key.api_key,
        });
    }

    let channels = cfg_obj
        .get("channels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // 1. 优先按显式 channelId 匹配
    let matched_channel = if let Some(ref cid) = explicit_channel_id {
        channels
            .iter()
            .find(|ch| channel_enabled(ch) && channel_matches_id(ch, cid))
    } else if !clean_model.is_empty() {
        // 2. 按 activeChannelId 优先，其次按模型名匹配已启用渠道
        active_channel_id
            .and_then(|cid| {
                channels.iter().find(|ch| {
                    channel_enabled(ch)
                        && channel_matches_id(ch, cid)
                        && channel_has_model(ch, &clean_model)
                })
            })
            .or_else(|| {
                channels
                    .iter()
                    .find(|ch| channel_enabled(ch) && channel_has_model(ch, &clean_model))
            })
            .or_else(|| {
                active_channel_id.and_then(|cid| {
                    channels
                        .iter()
                        .find(|ch| channel_enabled(ch) && channel_matches_id(ch, cid))
                })
            })
    } else {
        // 3. 未显式指定 textModel/assistantModel 时，从有文本模型的已启用渠道回退
        active_channel_id
            .and_then(|cid| {
                channels.iter().find(|ch| {
                    channel_enabled(ch)
                        && channel_matches_id(ch, cid)
                        && channel_first_text_model(ch).is_some()
                })
            })
            .or_else(|| {
                channels.iter().find(|ch| {
                    channel_enabled(ch)
                        && ch
                            .as_object()
                            .and_then(|o| str_field(o, "baseUrl"))
                            .is_some()
                        && channel_first_text_model(ch).is_some()
                })
            })
    };

    if let Some(ch_obj) = matched_channel.and_then(Value::as_object) {
        let base_url = str_field(ch_obj, "baseUrl").unwrap_or("").to_string();
        if base_url.is_empty() {
            return Err(ModelResolveError::NotConfigured(
                "已选文本模型所在渠道缺少 baseUrl，请完善渠道配置".to_string(),
            ));
        }
        let model = if !clean_model.is_empty() {
            clean_model
        } else {
            channel_first_text_model(&Value::Object(ch_obj.clone())).unwrap_or_default()
        };
        if model.is_empty() {
            return Err(ModelResolveError::NotConfigured(
                "未配置可用的文本模型，请在模型设置中选择文本模型".to_string(),
            ));
        }
        let channel_id = str_field(ch_obj, "id")
            .or(explicit_channel_id.as_deref())
            .unwrap_or("local")
            .to_string();
        let channel_name = str_field(ch_obj, "publicAlias")
            .or_else(|| str_field(ch_obj, "name"))
            .unwrap_or(&channel_id)
            .to_string();
        if channel_id == "beeftv" || str_field(ch_obj, "credentialRef") == Some("beeftv") {
            return Err(ModelResolveError::NotConfigured(
                "请选择官方连接中已授权的助手模型".into(),
            ));
        }
        let profile = ch_obj
            .get("modelProfiles")
            .and_then(Value::as_array)
            .and_then(|items| items.iter().find(|p| p["model"] == model));
        let protocol = protocol(profile, str_field(ch_obj, "apiFormat"))?;
        let api_key = decrypt_api_key(data_dir, ch_obj)?;
        return Ok(ResolvedTextModel {
            protocol,
            model,
            channel_id,
            channel_name,
            base_url,
            api_key,
        });
    }

    // 4. 若无 channels 数组，兼容顶层 baseUrl + textModel/model 配置
    if !clean_model.is_empty()
        && let Some(base_url) = str_field(cfg_obj, "baseUrl")
    {
        let api_key = decrypt_api_key(data_dir, cfg_obj)?;
        if !api_key.is_empty()
            || base_url.starts_with("http://127.0.0.1")
            || base_url.starts_with("http://localhost")
        {
            return Ok(ResolvedTextModel {
                protocol: protocol(None, str_field(cfg_obj, "apiFormat"))?,
                model: clean_model,
                channel_id: "default".to_string(),
                channel_name: "默认渠道".to_string(),
                base_url: base_url.to_string(),
                api_key,
            });
        }
    }

    Err(ModelResolveError::NotConfigured(
        "未配置文本模型或渠道，请在模型设置中配置文本模型后重试".to_string(),
    ))
}

pub async fn resolve_text_model(data_dir: &Path) -> Result<ResolvedTextModel, ModelResolveError> {
    let stored = beeftv_core::model_config::load(data_dir)
        .map_err(|err| ModelResolveError::CredentialError(err.public_message().to_string()))?;
    resolve_from_config_value(data_dir, &stored.config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_channel_prefixed_text_model_and_redacts_debug() {
        let cfg = json!({
            "revision": 3,
            "config": {
                "textModel": "ch-1::demo-chat-model",
                "channels": [
                    {
                        "id": "ch-1",
                        "name": "本地测试渠道",
                        "baseUrl": "http://127.0.0.1:9999/v1",
                        "apiKey": "secret-token-value-123",
                        "models": ["demo-chat-model"],
                        "enabled": true
                    }
                ]
            }
        });
        let resolved = resolve_from_config_value(Path::new("."), &cfg).unwrap();
        assert_eq!(resolved.model, "demo-chat-model");
        assert_eq!(resolved.channel_id, "ch-1");
        assert_eq!(resolved.channel_name, "本地测试渠道");
        assert_eq!(resolved.base_url, "http://127.0.0.1:9999/v1");
        assert!(!resolved.api_key.is_empty());

        let dbg = format!("{resolved:?}");
        assert!(!dbg.contains("secret-token-value-123"));
        assert!(dbg.contains("has_api_key: true"));
    }

    #[test]
    fn resolves_plain_model_name_and_assistant_model_override() {
        let cfg = json!({
            "config": {
                "textModel": "fallback-text",
                "assistantModel": "primary-text",
                "channels": [
                    {
                        "id": "ch-a",
                        "name": "A渠道",
                        "baseUrl": "http://127.0.0.1:8081/v1",
                        "apiKey": "",
                        "models": ["fallback-text", "primary-text"],
                        "enabled": true
                    }
                ]
            }
        });
        let resolved = resolve_from_config_value(Path::new("."), &cfg).unwrap();
        assert_eq!(resolved.model, "primary-text");
        assert_eq!(resolved.channel_id, "ch-a");
    }

    #[test]
    fn returns_not_configured_when_empty() {
        let cfg = json!({
            "revision": 1,
            "config": {
                "channels": [],
                "activeChannelId": "",
                "activeModelId": ""
            }
        });
        let err = resolve_from_config_value(Path::new("."), &cfg).unwrap_err();
        assert_eq!(err.reason(), "model_not_configured");
    }
}
