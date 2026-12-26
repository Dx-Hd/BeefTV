use super::TaskRunError;
use base64::Engine as _;
use beeftv_core::crypto;
use beeftv_db::{Database, models::TaskRow, repo};
use beeftv_media::{r2, storage::LocalResourceStore};
use beeftv_providers::client::SafeHttpClient;
use serde_json::{Value, json};

pub(super) struct ResolvedTaskProvider {
    pub(super) provider_label: String,
    pub(super) base_url: String,
    pub(super) api_key: String,
    pub(super) secret_key: String,
    pub(super) model: String,
    pub(super) plugin_id: Option<String>,
    pub(super) extra_headers: Vec<(String, String)>,
}

impl ResolvedTaskProvider {
    pub(super) fn client(&self, http: &SafeHttpClient) -> Result<SafeHttpClient, TaskRunError> {
        if self.provider_label == "beeftv" {
            return http
                .for_origin(&self.base_url)
                .map_err(|_| TaskRunError::failed("CONFIG_INVALID", "授权服务地址无效"));
        }
        Ok(http.clone())
    }
}

pub(super) fn normalize_task_mode(task_type: &str, input_val: &Value) -> String {
    if let Some(m) = input_val
        .get("mode")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "text" | "image" | "video" | "audio"))
    {
        return m;
    }
    let lower = task_type.trim().to_ascii_lowercase();
    let stripped = lower.strip_prefix("canvas_").unwrap_or(&lower);
    if matches!(stripped, "video" | "image" | "audio" | "text") {
        return stripped.to_string();
    }
    if stripped.contains("video") {
        "video".to_string()
    } else if stripped.contains("image") {
        "image".to_string()
    } else if stripped.contains("audio") {
        "audio".to_string()
    } else {
        "text".to_string()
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

fn extract_headers_list(val: Option<&Value>) -> Vec<(String, String)> {
    if let Some(map) = val.and_then(Value::as_object) {
        return map
            .iter()
            .filter_map(|(name, value)| {
                let name = name.trim();
                let value = value.as_str()?.trim();
                (!name.is_empty() && !value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
            })
            .collect();
    }
    let mut out = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !name.is_empty() && !value.is_empty() {
            out.push((name.to_string(), value.to_string()));
        }
    }
    out
}

fn decrypt_optional_field(
    db: &Database,
    obj: Option<&serde_json::Map<String, Value>>,
    encrypted_key: &str,
    plain_key: &str,
) -> Result<String, TaskRunError> {
    if let Some(enc) = obj
        .and_then(|o| o.get(encrypted_key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return crypto::decrypt(db.data_dir(), enc).map_err(|_| TaskRunError::Failed {
            code: "KEY_DECRYPT_FAILED".to_string(),
            message: "工作区渠道密钥解密失败，请检查 .settings-key".to_string(),
        });
    }
    if let Some(plain) = obj
        .and_then(|o| o.get(plain_key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(plain.to_string());
    }
    Ok(String::new())
}

fn load_saved_channels(
    dir: &std::path::Path,
    revision: Option<i64>,
) -> Result<Vec<Value>, TaskRunError> {
    let stored = beeftv_core::model_config::load(dir).map_err(|e| TaskRunError::Failed {
        code: "CONFIG_INVALID".into(),
        message: e.public_message().into(),
    })?;
    if revision.is_some_and(|n| n != stored.revision) {
        return Err(TaskRunError::failed(
            "CONFIG_INVALID",
            "渠道版本已变化，未使用新配置发送",
        ));
    }
    Ok(stored
        .config
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

pub(super) async fn resolve_task_provider(
    db: &Database,
    task: &TaskRow,
    input_val: &Value,
) -> Result<ResolvedTaskProvider, TaskRunError> {
    let cfg_obj = input_val.get("config").and_then(Value::as_object);
    let mut dir = db.data_dir().to_path_buf();
    let mut revision = input_val.pointer("/config/creationModelRevision").and_then(Value::as_i64);
    if task.task_type.starts_with("team_") {
        let (hosted, version, _) = super::execution(db, task).await?;
        if hosted {
            dir = beeftv_core::connection::system_dir(&dir);
        }
        revision = Some(version);
    }
    if let Some(provider) = super::managed::resolve(&dir, &task.model, input_val)? {
        return Ok(provider);
    }
    let raw_model_from_cfg = cfg_obj
        .and_then(|c| c.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (ch_from_task_model, clean_task_model) = split_channel_and_model(&task.model);
    let (ch_from_cfg_model, clean_cfg_model) = split_channel_and_model(raw_model_from_cfg);

    let clean_model = if !clean_cfg_model.is_empty() {
        clean_cfg_model
    } else {
        clean_task_model
    };
    let explicit_channel_id = cfg_obj
        .and_then(|c| c.get("channelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(ch_from_cfg_model)
        .or(ch_from_task_model);

    let saved_channels = load_saved_channels(&dir, revision)?;
    // 只允许凭明确渠道标识复用工作区密钥，同名模型不能推断凭据归属。
    let saved_obj = explicit_channel_id.as_deref().and_then(|id| {
        saved_channels
            .iter()
            .find(|ch| ch.get("id").and_then(Value::as_str) == Some(id))
            .and_then(Value::as_object)
    });
    if revision.is_some() && saved_obj.is_none() {
        return Err(TaskRunError::failed(
            "PROVIDER_NOT_CONFIGURED",
            "找不到已启用的渠道",
        ));
    }
    if saved_obj
        .and_then(|c| c.get("enabled"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err(TaskRunError::failed(
            "PROVIDER_NOT_CONFIGURED",
            "所选模型渠道已停用",
        ));
    }

    let base_url = cfg_obj
        .and_then(|c| c.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            saved_obj
                .and_then(|c| c.get("baseUrl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_string();

    if !base_url.is_empty() {
        if let Some(saved) = saved_obj {
            let saved_base = saved
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if saved_base.trim_end_matches('/') != base_url.trim_end_matches('/') {
                return Err(TaskRunError::failed(
                    "CONFIG_INVALID",
                    "请求地址与已保存渠道不一致，请重新选择模型",
                ));
            }
        }
        let mut api_key = decrypt_optional_field(db, cfg_obj, "apiKeyEncrypted", "apiKey")?;
        if api_key.is_empty() {
            api_key = decrypt_optional_field(db, saved_obj, "apiKeyEncrypted", "apiKey")?;
        }
        let mut secret_key =
            decrypt_optional_field(db, cfg_obj, "secretKeyEncrypted", "secretKey")?;
        if secret_key.is_empty() {
            secret_key = decrypt_optional_field(db, saved_obj, "secretKeyEncrypted", "secretKey")?;
        }

        let extra_headers = if let Some(saved) = saved_obj {
            extract_headers_list(saved.get("headers"))
        } else if let Some(encrypted) = cfg_obj
            .and_then(|cfg| cfg.get("headersEncrypted"))
            .and_then(Value::as_str)
        {
            let raw = crypto::decrypt(db.data_dir(), encrypted)
                .map_err(|_| TaskRunError::failed("KEY_DECRYPT_FAILED", "无法解密渠道请求头"))?;
            let headers = serde_json::from_str(&raw)
                .map_err(|_| TaskRunError::failed("CONFIG_INVALID", "渠道请求头格式无效"))?;
            extract_headers_list(Some(&headers))
        } else {
            extract_headers_list(cfg_obj.and_then(|c| c.get("headers")))
        };

        let profile_protocol = saved_obj
            .and_then(|c| c.get("modelProfiles"))
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|p| p.get("model").and_then(Value::as_str) == Some(clean_model.as_str()))
            })
            .and_then(|p| p.get("protocol"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let plugin_id = input_val
            .get("pluginId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cfg_obj
                    .and_then(|c| c.get("interfaceType"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or(profile_protocol)
            .or_else(|| {
                saved_obj
                    .and_then(|c| c.get("interfaceType"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                if normalize_task_mode(&task.task_type, input_val) != "text" {
                    return None;
                }
                [cfg_obj, saved_obj]
                    .into_iter()
                    .flatten()
                    .filter_map(|fields| fields.get("apiFormat").and_then(Value::as_str))
                    .map(str::trim)
                    .find(|s| !s.is_empty())
            })
            .map(ToOwned::to_owned);

        let saved_protocol = profile_protocol
            .or_else(|| {
                saved_obj
                    .and_then(|c| c.get("interfaceType"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(saved), Some(requested)) = (saved_protocol, plugin_id.as_deref())
            && saved != requested
        {
            return Err(TaskRunError::failed(
                "CONFIG_INVALID",
                "请求协议与已保存渠道不一致，请重新选择模型",
            ));
        }
        let provider_label = explicit_channel_id
            .or_else(|| {
                saved_obj
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| task.provider.clone());

        return Ok(ResolvedTaskProvider {
            provider_label,
            base_url,
            api_key,
            secret_key,
            model: clean_model,
            plugin_id,
            extra_headers,
        });
    }

    let provider_lower = task.provider.trim().to_ascii_lowercase();
    if provider_lower.is_empty() || provider_lower == "mock" {
        return Err(TaskRunError::failed(
            "PROVIDER_NOT_CONFIGURED",
            "未配置可用的模型渠道，请检查模型服务设置",
        ));
    }

    let setting = repo::find_provider_setting_by_provider(db.pool(), &task.user_id, &task.provider)
        .await
        .map_err(|e| TaskRunError::Failed {
            code: "DB_ERROR".to_string(),
            message: format!("读取渠道配置失败: {e}"),
        })?
        .ok_or_else(|| TaskRunError::Failed {
            code: "PROVIDER_NOT_CONFIGURED".to_string(),
            message: format!("未找到已启用的模型渠道配置: {}", task.provider),
        })?;

    if !setting.enabled || setting.base_url.trim().is_empty() {
        return Err(TaskRunError::failed(
            "PROVIDER_NOT_CONFIGURED",
            "所选模型渠道不可用",
        ));
    }
    let api_key = if setting.api_key_encrypted.is_empty() {
        String::new()
    } else {
        crypto::decrypt(db.data_dir(), &setting.api_key_encrypted).map_err(|_| {
            TaskRunError::Failed {
                code: "KEY_DECRYPT_FAILED".to_string(),
                message: "工作区渠道密钥解密失败，请检查 .settings-key".to_string(),
            }
        })?
    };

    let secret_key = if setting.secret_key_encrypted.is_empty() {
        String::new()
    } else {
        crypto::decrypt(db.data_dir(), &setting.secret_key_encrypted).map_err(|_| {
            TaskRunError::Failed {
                code: "KEY_DECRYPT_FAILED".to_string(),
                message: "工作区渠道 SecretKey 解密失败，请检查 .settings-key".to_string(),
            }
        })?
    };

    let model = if !clean_model.is_empty() {
        clean_model
    } else {
        setting.default_model.trim().to_string()
    };

    let extra_val: Value = serde_json::from_str(&setting.extra_json).unwrap_or_else(|_| json!({}));
    let plugin_id = input_val
        .get("pluginId")
        .and_then(Value::as_str)
        .or_else(|| extra_val.get("pluginId").and_then(Value::as_str))
        .map(ToOwned::to_owned);

    Ok(ResolvedTaskProvider {
        provider_label: task.provider.clone(),
        base_url: setting.base_url,
        api_key,
        secret_key,
        model,
        plugin_id,
        extra_headers: Vec::new(),
    })
}

pub(super) async fn hydrate_reference_media_urls(
    db: &Database,
    storage: &LocalResourceStore,
    user_id: &str,
    input_val: &mut Value,
) {
    let r2_cfg = r2::load_config(db.data_dir()).ok().filter(|c| c.enabled);
    for key in ["referenceImages", "referenceVideos", "referenceAudios"] {
        let Some(items) = input_val.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items.iter_mut() {
            if let Some(existing_url) = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| {
                    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("data:")
                })
                .map(ToOwned::to_owned)
            {
                if let Some(obj) = item.as_object_mut() {
                    let needs_value = obj
                        .get("value")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty());
                    if needs_value {
                        obj.insert("value".to_string(), json!(existing_url));
                    }
                }
                continue;
            }
            let Some(storage_key) = item
                .get("storageKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            else {
                continue;
            };
            let resource_id = storage_key
                .strip_prefix("resource:")
                .unwrap_or(&storage_key);
            let Ok(Some(res)) = repo::get_resource(db.pool(), user_id, resource_id).await else {
                continue;
            };
            let resolved_url = if res.provider == "s3" {
                if !res.public_url.trim().is_empty() && res.public_url.starts_with("http") {
                    Some(res.public_url.clone())
                } else if let Some(ref cfg) = r2_cfg {
                    r2::resolve_read_url(cfg, &res.object_key).ok()
                } else {
                    None
                }
            } else {
                storage.read_bytes(&res.object_key).await.ok().map(|bytes| {
                    let mime = if res.mime_type.trim().is_empty() {
                        "application/octet-stream"
                    } else {
                        res.mime_type.trim()
                    };
                    format!(
                        "data:{mime};base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(&bytes)
                    )
                })
            };
            if let Some(u) = resolved_url
                && let Some(obj) = item.as_object_mut()
            {
                obj.insert("url".to_string(), json!(u));
                obj.insert("value".to_string(), json!(u));
            }
        }
    }
}
