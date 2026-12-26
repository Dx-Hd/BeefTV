//! 模型目录与价格只认当前连接的服务端响应，用户可编辑的渠道配置不能提供官方价格。
use super::{call, successful, unavailable};
use beeftv_core::{
    AppError, Result,
    connection::{self, Snapshot},
    model_config,
};
use chrono::Utc;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

pub(crate) fn current_fingerprints(dir: &Path) -> Result<(String, String)> {
    Ok(connection::resolve(dir)?.fingerprints())
}

pub(crate) fn cached_catalog(dir: &Path) -> Result<Option<Value>> {
    let state = Snapshot::load(dir)?;
    if state.status != "connected" || !state.acked {
        return Ok(None);
    }
    let (connection, target) = state.credential(dir)?.fingerprints();
    Ok(state.catalog.filter(|value| {
        value["connectionFingerprint"] == connection
            && value["targetFingerprint"] == target
            && value["models"].is_array()
    }))
}

fn kind_and_protocol(model: &Value) -> (&'static str, &'static str) {
    let endpoints = model["supportedEndpointTypes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let contains = |key: &str| {
        endpoints
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(key)))
    };
    if [
        "audio.transcriptions",
        "audio-transcriptions",
        "transcriptions",
    ]
    .iter()
    .any(|key| contains(key))
    {
        return ("", "");
    }
    let media = &model["mediaCapabilities"]["audio"]["operations"];
    if media.as_array().is_some_and(|a| !a.is_empty())
        || media.as_object().is_some_and(|a| !a.is_empty())
    {
        return ("audio", "openai-audio");
    }
    if model["videoCapabilities"].is_object() {
        return ("video", "openai-videos");
    }
    if model["imageCapabilities"].is_object() {
        return ("image", "openai-image");
    }
    let declared = model["modelType"].as_str().unwrap_or_default();
    for (kind, protocol, keys) in [
        (
            "image",
            "openai-image",
            &["image-generation", "images", "images.generations"][..],
        ),
        (
            "video",
            "openai-videos",
            &["openai-video", "videos", "videos.generations"],
        ),
        ("audio", "openai-audio", &["audio.speech", "audio-speech"]),
        (
            "text",
            "openai-response",
            &["openai-response", "openai-response-compact", "responses"],
        ),
        ("text", "claude-api", &["anthropic", "messages"]),
        ("text", "gemini-generate-content", &["gemini"]),
        ("text", "chat-completion", &["openai", "chat.completions"]),
    ] {
        if (declared.is_empty() || declared == kind) && keys.iter().any(|k| contains(k)) {
            return (kind, protocol);
        }
    }
    match declared {
        "image" => ("image", "openai-image"),
        "video" => ("video", "openai-videos"),
        "audio" => ("audio", "openai-audio"),
        "text" => ("text", "chat-completion"),
        _ => ("", ""),
    }
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or("").trim()
}

fn valid_capability(kind: &str, raw: &Value, version: &str) -> bool {
    if !raw.is_object() || version.is_empty() {
        return false;
    }
    let refs = &raw["references"];
    let present = |fields: &[&str]| fields.iter().all(|field| refs[*field].is_u64());
    let supported = |fields: &[&str]| {
        fields
            .iter()
            .all(|field| raw[*field]["supported"].is_boolean())
    };
    let draft = match kind {
        "image_capabilities" => {
            if !present(&["promptMaxChars", "maxImages", "maxImageBytes"])
                || !refs["maskSupported"].is_boolean()
                || raw["maxOutputs"].as_u64().is_none_or(|v| v == 0)
                || !raw["size"]["allowCustom"].is_boolean()
                || !raw["size"]["parameter"].is_string()
                || !raw["size"]["default"].is_string()
                || !raw["quality"]["default"].is_string()
                || (raw["size"]["parameter"] != "none" && !raw["size"]["values"].is_array())
                || (raw["quality"]["supported"] == true && !raw["quality"]["values"].is_array())
                || !supported(&[
                    "quality",
                    "transparentBackground",
                    "responseFormat",
                    "outputFormat",
                ])
            {
                return false;
            }
            json!({"protocol":"openai-image","capabilityConfig":{"version":1,"image":raw}})
        }
        "video_capabilities" => {
            if !present(&["maxImages", "maxVideos", "maxAudios"])
                || !supported(&["generateAudio", "watermark"])
            {
                return false;
            }
            json!({"protocol":"openai-videos","videoCapabilitiesVersion":version,"capabilityConfig":{"version":1,"video":raw}})
        }
        "media_capabilities" => return true,
        _ => return false,
    };
    // 采用与“能力配置”相同的校验，但目录中只保留上游明确声明的值。
    beeftv_providers::capability::normalize(&draft).is_ok()
}

fn price_row(raw: &Value, legacy_video: bool) -> Option<Value> {
    let object = raw.as_object()?;
    if raw.get("currency").is_some_and(|v| v != "CNY") {
        return None;
    }
    let keys = if legacy_video {
        if raw["currency"] != "CNY"
            || !matches!(raw["mode"].as_str(), Some("seconds" | "tokens"))
            || raw["rates"]
                .as_object()
                .is_none_or(|rates| rates.is_empty())
        {
            return None;
        }
        &[
            "currency",
            "mode",
            "rates",
            "reference_image",
            "free_reference_images",
            "reference_invoice",
        ][..]
    } else {
        if !matches!(
            raw["mode"].as_str(),
            Some("per_request" | "video_tokens" | "tokens")
        ) {
            return None;
        }
        &[
            "mode",
            "display_kind",
            "per_request_cny",
            "per_second_cny",
            "video_input_per_second_cny",
            "reference_image_cny",
            "free_reference_images",
            "image_price_table",
            "video_official",
            "video_token_rates",
            "input_cny",
            "invoice_billing",
            "reference_invoice",
        ]
    };
    let mut fields = serde_json::Map::new();
    for key in keys {
        if let Some(value) = object.get(*key).filter(|v| !v.is_null()) {
            fields.insert((*key).to_owned(), value.clone());
        }
    }
    let declared = [
        "per_request_cny",
        "per_second_cny",
        "video_official",
        "video_token_rates",
        "input_cny",
        "invoice_billing",
        "image_price_table",
        "rates",
    ];
    if !declared.iter().any(|field| fields.contains_key(*field)) {
        return None;
    }
    for field in [
        "per_request_cny",
        "input_cny",
        "reference_image_cny",
        "reference_image",
        "free_reference_images",
    ] {
        if let Some(amount) = fields.get(field) {
            let valid = amount
                .as_f64()
                .or_else(|| amount.as_str()?.parse().ok())
                .is_some_and(|n| n.is_finite() && n >= 0.);
            if !valid {
                return None;
            }
        }
    }
    Some(Value::Object(fields))
}

fn scrub_metadata(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| {
                !matches!(
                    key.replace(['_', '-'], "").to_ascii_lowercase().as_str(),
                    "devicecode"
                        | "usercode"
                        | "verificationuri"
                        | "verificationuricomplete"
                        | "url"
                        | "error"
                        | "errordescription"
                ) && !key.contains("://")
            });
            for entry in fields.values_mut() {
                scrub_metadata(entry);
            }
        }
        Value::Array(rows) => rows.iter_mut().for_each(scrub_metadata),
        Value::String(s) if s.contains("://") => s.clear(),
        _ => {}
    }
}

fn normalize_models(payload: &Value, prices: &Value) -> Result<Vec<Value>> {
    if !successful(payload) {
        return Err(unavailable());
    }
    let rows = payload["data"].as_array().ok_or_else(unavailable)?;
    let mut price_map = HashMap::new();
    if successful(prices)
        && prices["success"] == true
        && prices["data"]["currency"] == "CNY"
        && let Some(entries) = prices["data"]["models"].as_array()
    {
        for price in entries {
            let name = string(&price["model_name"]);
            if !name.is_empty() {
                price_map.insert(name, price);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for raw in rows {
        let mut id = string(&raw["id"]);
        if id.is_empty() {
            id = string(&raw["name"]);
        }
        if id.is_empty()
            || id.contains("::")
            || id.contains("://")
            || id.chars().any(char::is_control)
            || !seen.insert(id)
        {
            continue;
        }
        let endpoints = raw["supported_endpoint_types"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .collect::<Vec<_>>();
        let mut model = json!({
            "id":id,"displayName":string(&raw["display_name"]),
            "modelType":string(&raw["model_type"]).to_lowercase(),
            "supportedEndpointTypes":endpoints,
        });
        for (from, to) in [
            ("image_capabilities", "imageCapabilities"),
            ("video_capabilities", "videoCapabilities"),
            ("media_capabilities", "mediaCapabilities"),
        ] {
            let Some(capability) = raw.get(from).filter(|v| !v.is_null()) else {
                continue;
            };
            let version = string(&raw[format!("{from}_version")]);
            if !valid_capability(from, capability, version) {
                if from == "image_capabilities" {
                    return Err(unavailable());
                }
                continue;
            }
            model[to] = capability.clone();
            model[format!("{to}Version")] = json!(version);
        }
        if let Some(row) = price_row(&raw["video_pricing"], true) {
            model["videoPricing"] = row;
        }
        if let Some(row) = price_map.get(id).and_then(|row| price_row(row, false)) {
            model["pricing"] = row;
        }
        let (capability, protocol) = kind_and_protocol(&model);
        model["capability"] = json!(capability);
        model["protocol"] = json!(protocol);
        model_config::hide(&mut model);
        scrub_metadata(&mut model);
        models.push(model);
    }
    if !rows.is_empty() && models.is_empty() {
        return Err(unavailable());
    }
    Ok(models)
}

pub(crate) async fn refresh_catalog(dir: &Path) -> Result<Value> {
    let state = Snapshot::load(dir)?;
    if state.status == "connecting" {
        return Err(AppError::conflict("正在同步官方算力目录"));
    }
    sync_snapshot(dir, state).await
}

pub(super) async fn sync_snapshot(dir: &Path, mut state: Snapshot) -> Result<Value> {
    let cred = state.credential(dir)?;
    let (code, payload) = call(
        &cred.base_url,
        Method::GET,
        "/v1/models",
        Some(&cred.api_key),
        None,
    )
    .await?;
    if matches!(code, 401 | 403) {
        Snapshot::empty("revoked").store(dir, state.revision)?;
        return Err(AppError::conflict("官方算力授权已失效，请重新连接"));
    }
    if code != 200 {
        return Err(unavailable());
    }
    let prices = match call(
        &cred.base_url,
        Method::GET,
        "/api/enterprise/catalog",
        None,
        None,
    )
    .await
    {
        Ok((200, prices)) => prices,
        _ => Value::Null,
    };
    let models = normalize_models(&payload, &prices)?;
    let (connection, target) = cred.fingerprints();
    let value =
        json!({"models":models,"connectionFingerprint":connection,"targetFingerprint":target});
    if value.to_string().contains(&cred.api_key) {
        return Err(unavailable());
    }
    state.catalog = Some(value.clone());
    state.status = "connected".into();
    if state.connected_at.is_empty() {
        state.connected_at = Utc::now().to_rfc3339();
    }
    state.store(dir, state.revision)?;
    Ok(value)
}

fn profile(item: &Value) -> Value {
    let mut model = json!({
        "model":item["id"], "displayName":item["displayName"],
        "capability":item["capability"], "protocol":item["protocol"],
        "supportedEndpointTypes":item["supportedEndpointTypes"],
        "pricing":item["pricing"], "videoPricing":item["videoPricing"],
    });
    for key in [
        "imageCapabilitiesVersion",
        "videoCapabilitiesVersion",
        "mediaCapabilities",
        "mediaCapabilitiesVersion",
    ] {
        if let Some(value) = item.get(key) {
            model[key] = value.clone();
        }
    }
    for (object, field) in [
        ("imageCapabilities", "image"),
        ("videoCapabilities", "video"),
    ] {
        if let Some(value) = item.get(object) {
            model["capabilityConfig"]["version"] = json!(1);
            model["capabilityConfig"][field] = value.clone();
        }
    }
    model
}

pub(crate) fn project_catalog(dir: &Path, config: &mut Value) -> Result<()> {
    let channels = config
        .as_object_mut()
        .ok_or_else(|| AppError::conflict("工作区模型配置无效"))?
        .entry("channels")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| AppError::conflict("工作区模型渠道无效"))?;
    channels.retain(|ch| ch["id"] != "beeftv" && ch["credentialRef"] != "beeftv");
    let Some(catalog) = cached_catalog(dir)? else {
        return Ok(());
    };
    let items = catalog["models"].as_array().ok_or_else(unavailable)?;
    let mut ids = Vec::new();
    let mut profiles = Vec::new();
    for item in items {
        if string(&item["capability"]).is_empty() {
            continue;
        }
        ids.push(&item["id"]);
        profiles.push(profile(item));
    }
    channels.insert(0,json!({
        "id":"beeftv", "name":"BeefTV 官方算力", "enabled":true,"pinned":true,
        "baseUrl":format!("{}/v1",connection::origin()?), "apiFormat":"openai",
        "models":ids, "modelProfiles":profiles,"credentialRef":"beeftv","apiKey":"","secretKey":"","headers":[],
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_amounts_and_partial_capabilities_are_not_published() {
        let item = json!({"id":"still","model_type":"image","supported_endpoint_types":["images"]});
        let payload = json!({"data":[item]});
        let mut prices = json!({"success":true,"data":{"currency":"USD","models":[
            {"model_name":"still","mode":"per_request","per_request_cny":1}
        ]}});
        assert!(
            normalize_models(&payload, &prices).unwrap()[0]
                .get("pricing")
                .is_none()
        );
        prices["data"]["currency"] = json!("CNY");
        prices["data"]["models"][0]["per_request_cny"] = json!(-5);
        assert!(
            normalize_models(&payload, &prices).unwrap()[0]
                .get("pricing")
                .is_none()
        );
        let mut response = payload.clone();
        response["success"] = json!(false);
        assert!(normalize_models(&response, &prices).is_err());
        response = payload;
        response["data"][0]["image_capabilities"] = json!({"maxOutputs":1});
        response["data"][0]["image_capabilities_version"] = json!("v1");
        assert!(normalize_models(&response, &prices).is_err());
    }
}
