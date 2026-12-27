//! 授权绑定在受理时完成。执行、恢复和取消只能使用同一连接、同一模型和已确认的协议。
use super::{
    TaskRunError,
    channel::{ResolvedTaskProvider, normalize_task_mode},
};
use beeftv_core::{
    AppError, Result,
    connection::{Credential, Snapshot},
};
use serde_json::{Value, json};
use std::path::Path;

fn mismatch() -> AppError {
    AppError::conflict("官方算力连接或模型已变化，请重新读取模型目录")
}

fn selected(input: &Value) -> Result<bool> {
    let c = &input["config"];
    match c.get("credentialRef") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(s)) if s.is_empty() => Ok(false),
        Some(Value::String(s)) if s == "beeftv" => Ok(true),
        _ => Err(AppError::bad_request("不支持此凭据来源")),
    }
}

fn requested_model<'a>(task_model: &'a str, input: &'a Value) -> Result<&'a str> {
    let c = &input["config"];
    let name = c["model"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(task_model)
        .trim();
    let name = name.strip_prefix("beeftv::").unwrap_or(name);
    if name.is_empty()
        || name.contains("::")
        || name.chars().any(char::is_control)
        || (!task_model.trim().is_empty()
            && task_model
                .trim()
                .strip_prefix("beeftv::")
                .unwrap_or(task_model.trim())
                != name)
    {
        return Err(mismatch());
    }
    Ok(name)
}

fn validate_endpoint(c: &Value, credential: &Credential) -> Result<()> {
    let url = c["baseUrl"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/');
    let id = c["channelId"].as_str().unwrap_or_default();
    if (!url.is_empty()
        && url != credential.base_url
        && url != format!("{}/v1", credential.base_url))
        || !matches!(id, "" | "beeftv")
        || ["apiKeyEncrypted", "secretKeyEncrypted", "headersEncrypted"]
            .iter()
            .any(|key| c.get(key).is_some())
    {
        return Err(AppError::bad_request("受管渠道不能覆盖服务地址或凭据"));
    }
    Ok(())
}

pub fn bind_managed_task(
    dir: &Path,
    task_type: &str,
    task_model: &str,
    input: &mut Value,
) -> Result<()> {
    if !selected(input)? {
        return Ok(());
    }
    let kind = normalize_task_mode(task_type, input);
    let media = matches!(kind.as_str(), "image" | "video" | "audio");
    if media && !task_type.starts_with("team_") {
        super::references::normalize(input)?;
    }
    let snapshot = Snapshot::load(dir)?;
    if snapshot.status != "connected" {
        return Err(mismatch());
    }
    let credential = snapshot.credential(dir)?;
    let id = requested_model(task_model, input)?;
    let config = &input["config"];
    validate_endpoint(config, &credential)?;
    let (connection, target) = credential.fingerprints();
    let catalog = snapshot.catalog.as_ref().ok_or_else(mismatch)?;
    if catalog["connectionFingerprint"] != connection || catalog["targetFingerprint"] != target {
        return Err(mismatch());
    }
    let effective = task_type
        .strip_prefix("canvas_")
        .or_else(|| task_type.strip_prefix("team_"))
        .unwrap_or(task_type);
    if (media || matches!(effective, "image" | "video" | "audio")) && effective != kind {
        return Err(AppError::bad_request("生成类型与官方媒体任务不一致"));
    }
    let model = catalog["models"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|v| v["id"] == id && v["capability"] == kind)
        })
        .ok_or_else(mismatch)?;
    let protocol = model["protocol"]
        .as_str()
        .filter(|p| !p.is_empty())
        .ok_or_else(mismatch)?;
    if [input["pluginId"].as_str(), config["interfaceType"].as_str()]
        .into_iter()
        .flatten()
        .any(|p| !p.is_empty() && p != protocol)
    {
        return Err(mismatch());
    }
    let mut receipt = json!({"connection":connection,"protocol":protocol,"model":id});
    if !task_type.starts_with("team_") && media {
        receipt["media"] = json!(kind);
        receipt["wire"] = json!(super::team_media::PROTOCOL);
        receipt["origin"] = json!(beeftv_core::password::sha256_hex(&credential.base_url));
        for (version, key) in [
            ("imageCapabilitiesVersion", "imageCapabilities"),
            ("videoCapabilitiesVersion", "videoCapabilities"),
            ("mediaCapabilitiesVersion", "mediaCapabilities"),
        ] {
            if let Some(v) = model
                .get(version)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                receipt[version] = json!(v);
            }
            if let Some(v) = model.get(key).filter(|s| s.is_object()) {
                receipt[key] = v.clone();
            }
        }
        input["config"]["mediaProtocolVersion"] = json!(super::team_media::PROTOCOL);
    }
    input["config"]["managedReceipt"] = receipt;
    Ok(())
}

pub(super) fn resolve(
    dir: &Path,
    task_model: &str,
    input: &Value,
) -> std::result::Result<Option<ResolvedTaskProvider>, TaskRunError> {
    let invalid = || TaskRunError::failed("CONFIG_INVALID", "官方算力授权与原单不一致，未发送请求");
    if !selected(input).map_err(|_| invalid())? {
        return Ok(None);
    }
    let config = &input["config"];
    let receipt = &config["managedReceipt"];
    let credential = beeftv_core::connection::resolve(dir).map_err(|_| invalid())?;
    validate_endpoint(config, &credential).map_err(|_| invalid())?;
    let id = requested_model(task_model, input).map_err(|_| invalid())?;
    let (connection, target) = credential.fingerprints();
    if receipt["connection"] != connection
        || receipt["model"] != id
        || receipt
            .get("origin")
            .is_some_and(|v| v != &beeftv_core::password::sha256_hex(&credential.base_url))
        || receipt.get("target").is_some_and(|v| v != &target)
    {
        return Err(invalid());
    }
    let protocol = receipt["protocol"]
        .as_str()
        .filter(|p| !p.is_empty())
        .ok_or_else(invalid)?;
    Ok(Some(ResolvedTaskProvider {
        provider_label: "beeftv".to_owned(),
        base_url: format!("{}/v1", credential.base_url),
        api_key: credential.api_key,
        secret_key: String::new(),
        model: id.to_owned(),
        plugin_id: Some(protocol.to_owned()),
        reference_transport: Value::Null,
        extra_headers: vec![],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use beeftv_core::{connection, crypto, model_config};
    use uuid::Uuid;

    #[test]
    fn bound_receipt_does_not_survive_revocation_or_change_of_authority() {
        let root = std::env::temp_dir().join(format!("beeftv-managed-{}", Uuid::new_v4()));
        let origin = connection::origin().unwrap();
        let mut snapshot = Snapshot {
            authorization_origin: origin.clone(),
            provider_base_url: origin.clone(),
            market: "enterprise".to_owned(),
            group: "enterprise".to_owned(),
            token_id: "18".to_owned(),
            account: json!({"id":21}),
            acked: true,
            encrypted_api_key: crypto::encrypt(&root, "fixture-managed-key").unwrap(),
            ..Snapshot::empty("connected")
        };
        let (conn, target) = snapshot.credential(&root).unwrap().fingerprints();
        snapshot.catalog = Some(
            json!({"connectionFingerprint":conn,"targetFingerprint":target,
        "models":[{"id":"sample","capability":"text","protocol":"chat-completion"}]}),
        );
        snapshot.store(&root, 0).unwrap();
        let mut input = json!({"config":{"credentialRef":"beeftv","baseUrl":format!("{origin}/v1"),"model":"sample"}});
        for (field, v) in [
            ("baseUrl", "https://other.invalid"),
            ("model", "other"),
            ("interfaceType", "another-protocol"),
            ("channelId", "personal"),
        ] {
            let mut bad = input.clone();
            bad["config"][field] = json!(v);
            assert!(bind_managed_task(&root, "canvas_text", "sample", &mut bad).is_err());
        }
        assert!(resolve(&root, "sample", &input).is_err());
        bind_managed_task(&root, "canvas_text", "sample", &mut input).unwrap();
        assert!(!input.to_string().contains("fixture-managed-key"));
        let provider = resolve(&root, "sample", &input).unwrap().unwrap();
        assert_eq!(provider.api_key, "fixture-managed-key");
        assert_eq!(provider.plugin_id.as_deref(), Some("chat-completion"));
        let mut public = input.clone();
        model_config::hide(&mut public);
        assert!(!public.to_string().contains(&conn));
        snapshot.token_id = "19".to_owned();
        snapshot.store(&root, 1).unwrap();
        assert!(resolve(&root, "sample", &input).is_err());
        Snapshot::empty("disconnected").store(&root, 2).unwrap();
        assert!(resolve(&root, "sample", &input).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
