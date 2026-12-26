use super::*;
use beeftv_core::{connection, model_config};
use beeftv_domain::pricing::Kind;
use beeftv_providers::{channelurl, outbound::OutboundPolicy};
use reqwest::header::{HeaderName, HeaderValue};
use std::{collections::BTreeMap, path::Path};
use url::Url;

pub(super) struct Model {
    pub id: String,
    pub url: String,
    pub headers: HeaderMap,
    pub config_rev: i64,
    pub rate_rev: i64,
    pub rows: Vec<Value>,
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default().trim()
}

impl Model {
    pub fn view(&self, key: &str) -> Value {
        let minimum = |field: &str| self.rows.iter().filter_map(|v| v[field].as_i64()).min();
        let stages: Vec<Value> = self
            .rows
            .iter()
            .map(|v| json!({"stage":v["stage"],"points":v["pointsPerCall"]}))
            .collect();
        json!({"modelKey":key,"displayName":self.id,"configRevision":self.config_rev,"rateRevision":self.rate_rev,
            "maxOutputTokens":minimum("maxOutputTokens"),"maxImageBytes":minimum("maxImageBytes"),
            "maxImagePixels":minimum("maxImagePixels"),"stages":stages})
    }
    pub fn digest_headers(&self) -> String {
        let ordered: BTreeMap<_, _> = self
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes()))
            .collect();
        art::digest(serde_json::to_vec(&ordered).expect("header map"))
    }
}

fn add_header(headers: &mut HeaderMap, name: &str, raw: &str) -> Option<()> {
    if raw.is_empty() && name.is_empty() {
        return Some(());
    }
    let name = HeaderName::from_bytes(name.trim().as_bytes()).ok()?;
    if matches!(
        name.as_str(),
        "content-length"
            | "transfer-encoding"
            | "host"
            | "connection"
            | "upgrade"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "authorization"
            | "te"
            | "trailer"
            | "proxy-connection"
            | "forwarded"
            | "expect"
    ) || name.as_str().starts_with("x-forwarded-")
        || headers.contains_key(&name)
    {
        return None;
    }
    let val = HeaderValue::from_str(raw.trim()).ok()?;
    headers.insert(name, val);
    Some(())
}

fn target(dir: &Path, channels: &[Value], key: &str) -> Option<(String, String, HeaderMap)> {
    let (channel, id) = key.split_once("::")?;
    if channel.is_empty() || id.is_empty() {
        return None;
    }
    let mut matching = channels.iter().filter(|c| c["id"] == channel);
    let c = matching.next()?;
    if matching.next().is_some()
        || c["enabled"] != true
        || !c["models"].as_array()?.iter().any(|v| v == id || v["id"] == id)
    {
        return None;
    }
    let mut profiles = c["modelProfiles"].as_array()?.iter().filter(|p| p["model"] == id);
    let profile = profiles.next()?;
    if profiles.next().is_some()
        || profile["enabled"] == false
        || profile["available"] == false
        || text(&profile["protocol"]) != "chat-completion"
        || text(&profile["capability"]) != "text"
    {
        return None;
    }
    let mut headers = HeaderMap::new();
    let (base, token) = if channel == "beeftv" {
        let secret = connection::resolve(dir).ok()?;
        (
            format!("{}/v1", secret.base_url.trim_end_matches('/')),
            secret.api_key,
        )
    } else {
        match &c["headers"] {
            Value::Array(items) => {
                for item in items {
                    let name = item.get("name").or_else(|| item.get("key"))?.as_str()?;
                    add_header(&mut headers, name, item["value"].as_str()?)?;
                }
            }
            Value::Object(items) => {
                for (key, val) in items {
                    add_header(&mut headers, key, val.as_str()?)?;
                }
            }
            Value::Null => (),
            _ => return None,
        }
        (text(&c["baseUrl"]).to_owned(), text(&c["apiKey"]).to_owned())
    };
    if token.trim().is_empty() {
        return None;
    }
    headers.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).ok()?,
    );
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    let url = Url::parse(&channelurl::join(&base, "/chat/completions", "/v1")).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    if let Ok(ip) = host.trim_matches(['[', ']']).parse() {
        OutboundPolicy::from_env().validate_ip(ip, host).ok()?;
    }
    Some((id.into(), url.into(), headers))
}

pub(super) async fn catalog(s: &AppState) -> Result<BTreeMap<String, Model>, ApiError> {
    let rates = Kind::Art.load(&s.db).await?;
    let dir = crate::access::SystemModels::directory(s);
    let models = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let mut stored = model_config::load(&dir)?;
        crate::routes_connection::project_catalog(&dir, &mut stored.config)?;
        let mut groups = BTreeMap::new();
        for rate in rates["items"].as_array().into_iter().flatten() {
            let key = text(&rate["modelKey"]);
            groups
                .entry(key)
                .or_insert_with(BTreeMap::new)
                .insert(text(&rate["stage"]), rate);
        }
        let mut out = BTreeMap::new();
        let channels = stored.config["channels"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (key, items) in groups {
            if items.len() != art::STAGES.len() || stored.revision < 0 {
                continue;
            }
            let Some((id, url, headers)) = target(&dir, channels, key) else {
                continue;
            };
            let rows: Vec<_> = art::STAGES
                .iter()
                .filter_map(|stage| items.get(stage).copied().cloned())
                .collect();
            if rows.len() != art::STAGES.len() {
                continue;
            }
            out.insert(
                key.to_owned(),
                Model {
                    id,
                    url,
                    headers,
                    config_rev: stored.revision,
                    rate_rev: rates["revision"].as_i64().unwrap_or_default(),
                    rows,
                },
            );
        }
        Ok(out)
    })
    .await
    .map_err(AppError::internal)??;
    Ok(models)
}
