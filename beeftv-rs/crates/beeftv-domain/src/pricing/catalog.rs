use super::{Kind, Target, estimate::match_row};
use beeftv_core::{
    Result,
    model_config::{self, StoredModelConfig},
};
use beeftv_db::Database;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

struct Model {
    profile: Value,
    protocol: String,
    capability: String,
    display: String,
}

pub struct Catalog {
    revision: i64,
    models: BTreeMap<String, Model>,
}

fn available(channel: &Value, profile: &Value) -> bool {
    if channel["enabled"] == false || profile["available"] == false || profile["enabled"] == false {
        return false;
    }
    let base = channel["baseUrl"].as_str().unwrap_or("").trim();
    let connected = base.starts_with("https://") || base.starts_with("http://");
    connected
        && (profile["authType"] == "none"
            || (channel["credentialRef"] == "beeftv" && channel["id"] == "beeftv")
            || channel["apiKey"]
                .as_str()
                .is_some_and(|v| !v.trim().is_empty())
            || channel["headers"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|h| h["value"].as_str().is_some_and(|v| !v.trim().is_empty()))
            }))
}

fn protocol_kind(protocol: &str) -> &'static str {
    match protocol {
        "openai-image" | "gemini-image" => "image",
        "newapi"
        | "newapi-video-references"
        | "newapi-channel-2"
        | "gemini-veo"
        | "openai-video"
        | "openai-videos" => "video",
        "openai-audio" => "audio",
        "chat-completion" | "responses" | "claude-api" | "gemini-generate-content" => "text",
        _ => "",
    }
}

impl Catalog {
    pub fn from_config(stored: &StoredModelConfig) -> Self {
        Self::channels(stored, false)
    }

    // 个人本地渠道允许无鉴权的模型服务。团队目录仍按授权和费率筛选。
    pub fn workflow_models(stored: &StoredModelConfig) -> Vec<Value> {
        Self::channels(stored, true)
            .models
            .into_iter()
            .filter_map(|(key, m)| {
                let (channel, model) = key.split_once("::")?;
                if m.protocol.trim().is_empty()
                    || super::upscale_model_id(model).is_some()
                    || super::upscale_modes()
                        .iter()
                        .filter_map(|r| r["models"].as_array()?.first()?.as_str())
                        .any(|name| super::upscale_model_id(name) == Some(model))
                {
                    return None;
                }
                let mut row = json!({"modelKey":key,"capability":m.capability,"protocol":m.protocol,
                "displayName":format!("{} · {}",m.display,channel)});
                if let Some(c) = m.profile.get("capabilityConfig").filter(|c| c.is_object()) {
                    row["capabilityConfig"] = c.clone();
                }
                model_config::hide(&mut row);
                Some(row)
            })
            .collect()
    }

    fn channels(stored: &StoredModelConfig, personal: bool) -> Self {
        let mut models = BTreeMap::new();
        for ch in stored.config["channels"].as_array().into_iter().flatten() {
            let Some(id) = ch["id"]
                .as_str()
                .filter(|s| !s.is_empty() && !s.contains("::"))
            else {
                continue;
            };
            for entry in ch["models"].as_array().into_iter().flatten() {
                let Some(model) = entry
                    .as_str()
                    .or_else(|| entry["id"].as_str())
                    .filter(|m| !m.is_empty())
                else {
                    continue;
                };
                let profile = ch["modelProfiles"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["model"] == model)
                    .unwrap_or(entry);
                if personal {
                    let base = ch["baseUrl"].as_str().unwrap_or("").trim();
                    if ch["enabled"] == false
                        || profile["available"] == false
                        || profile["enabled"] == false
                        || !(base.starts_with("https://") || base.starts_with("http://"))
                    {
                        continue;
                    }
                } else if !available(ch, profile) {
                    continue;
                }
                let protocol = profile["protocol"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| ch["interfaceType"].as_str())
                    .or_else(|| personal.then(|| ch["apiFormat"].as_str()).flatten())
                    .unwrap_or("");
                let guessed = match (personal, protocol) {
                    (true, "openai-images") => "image",
                    (true, "openai-response" | "chat-completions") => "text",
                    _ => protocol_kind(protocol),
                };
                let capability = profile["capability"].as_str().unwrap_or(guessed);
                if !matches!(capability, "video" | "audio" | "image" | "text")
                    || (!guessed.is_empty() && guessed != capability)
                {
                    continue;
                }
                let display = profile["displayName"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(model);
                models.insert(
                    format!("{id}::{model}"),
                    Model {
                        profile: profile.clone(),
                        display: display.to_owned(),
                        protocol: protocol.to_owned(),
                        capability: capability.to_owned(),
                    },
                );
            }
        }
        Self {
            revision: stored.revision,
            models,
        }
    }

    pub(super) fn pricing(&self, target: &Target) -> Option<&Value> {
        let row = self.models.get(target.model_key.trim())?;
        if row.capability != target.kind {
            return None;
        }
        row.profile
            .get("pricing")
            .filter(|v| v.is_object())
            .or_else(|| {
                row.profile
                    .get("videoPricing")
                    .filter(|v| target.kind == "video" && v.is_object())
            })
    }

    pub async fn team_models(&self, db: &Database, text: bool) -> Result<Value> {
        let mut visible = Vec::new();
        let mut included = HashSet::new();
        let kinds: &[Kind] = if text { &[Kind::Text] } else { &Kind::MEDIA };
        for &kind in kinds {
            let rates = kind.load(db).await?;
            for r in rates["items"].as_array().into_iter().flatten() {
                let Some(key) = r["modelKey"].as_str() else {
                    continue;
                };
                let Some(m) = self.models.get(key) else {
                    continue;
                };
                if m.capability != kind.label() || included.contains(key) || !m.supports(kind, r) {
                    continue;
                }
                let mut row = json!({"modelKey":key,"capability":m.capability,"protocol":m.protocol,
                    "displayName":m.display,"configRevision":self.revision,"rateRevision":rates["revision"]});
                if text {
                    row["maxOutputTokens"] = r["maxOutputTokens"].clone();
                    row["pointsPerCall"] = r["pointsPerCall"].clone();
                } else {
                    if let Some(conf) = m.profile["capabilityConfig"]
                        .get(kind.label())
                        .filter(|v| v.is_object())
                    {
                        row["capabilityConfig"] = json!({(kind.label()):conf});
                    }
                    if kind == Kind::Video {
                        for k in [
                            "canvasReferenceLimits",
                            "videoCapabilitiesVersion",
                            "supportsFirstFrame",
                        ] {
                            if let Some(v) = m.profile.get(k) {
                                row[k] = v.clone();
                            }
                        }
                    }
                    if kind == Kind::Audio && m.profile["audioOptions"].is_object() {
                        row["audioOptions"] = m.profile["audioOptions"].clone();
                    }
                }
                model_config::hide(&mut row);
                included.insert(key.to_owned());
                visible.push(row);
            }
        }
        Ok(json!({"models":visible}))
    }
}

impl Model {
    fn supports(&self, kind: Kind, r: &Value) -> bool {
        let cap = &self.profile["capabilityConfig"][kind.label()];
        let mut test = Target {
            model_key: r["modelKey"].as_str().unwrap_or_default().into(),
            kind: kind.label().into(),
            ..Default::default()
        };
        match (kind, self.protocol.as_str()) {
            (Kind::Text, "chat-completion") => return true,
            (Kind::Image, "openai-image") => {
                for key in ["size", "quality"] {
                    test.parameters
                        .insert(key.into(), r[key].as_str().unwrap_or_default().into());
                }
            }
            (
                Kind::Video,
                "newapi" | "newapi-video-references" | "newapi-channel-2" | "openai-videos",
            ) => {
                let resolution = r["resolution"].as_str().unwrap_or_default();
                if cap["resolutions"].as_array().is_some_and(|a| {
                    !a.is_empty()
                        && !a.iter().any(|q| {
                            q.as_str()
                                .is_some_and(|s| s.eq_ignore_ascii_case(resolution))
                        })
                }) {
                    return false;
                }
                test.parameters.insert("vquality".into(), resolution.into());
                test.parameters.insert("seconds".into(), "1".into());
                test.parameters.insert("size".into(), "16:9".into());
                if cap["generateAudio"]["supported"] == false
                    && cap["generateAudio"]["default"] == true
                {
                    test.parameters
                        .insert("generateAudio".into(), "true".into());
                }
            }
            (Kind::Audio, "openai-audio") => {
                test.text = "a".into();
                for (param, key) in [("audioVoice", "voice"), ("audioFormat", "format")] {
                    test.parameters
                        .insert(param.into(), r[key].as_str().unwrap_or_default().into());
                }
            }
            _ => return false,
        }
        match_row(&test, r).is_some()
    }
}

pub fn transcription_models(catalog: &Value) -> Vec<Value> {
    let mut seen = HashSet::new();
    catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str()?.trim();
            if id.is_empty()
                || id.len() > 240
                || id.chars().any(char::is_control)
                || !item["supportedEndpointTypes"]
                    .as_array()?
                    .iter()
                    .any(|v| v == "audio.transcriptions")
                || !seen.insert(id)
            {
                return None;
            }
            let display = item["displayName"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 240)
                .unwrap_or(id);
            Some(json!({"id":id,"displayName":display}))
        })
        .collect()
}
