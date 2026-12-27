//! 参考媒体仅在任务执行时解引用。预检不打开文件、不创建外部上传，也不把临时链接写回任务。
mod hydrate;
use super::{ResolvedTaskProvider, channel};
use beeftv_core::{AppError, ErrorReason, Result};
use beeftv_db::{Database, models::ResourceRow, repo};
use beeftv_media::r2::{self, ReferenceStorageConfig};
use beeftv_providers::{
    ark_private_assets::valid_id,
    plugin_runtime::{MediaTransport, PluginRegistry},
};
use reqwest::Url;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

fn field<'a>(media: &'a Value, key: &str) -> &'a str {
    media
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

fn invalid() -> AppError {
    AppError::bad_request("参考素材不存在、尚未就绪或不属于当前工作区")
}

/// Web 单列 mask；旧任务及团队画布把蒙版放在带角色的参考图数组中。
pub fn image_mask(input: &Value) -> Result<Option<&Value>> {
    let mut mask = input.get("mask").filter(|v| !v.is_null());
    let mut originals = 0;
    for item in input[active_group(input, "referenceImages", "images")?]
        .as_array()
        .into_iter()
        .flatten()
    {
        if field(item, "role") == "mask" {
            if mask.replace(item).is_some() {
                return Err(AppError::bad_request("只能提交一个遮罩"));
            }
        } else {
            originals += 1;
        }
    }
    if let Some(media) = mask
        && (!media.is_object() || originals == 0)
    {
        return Err(AppError::bad_request("局部编辑需要原图和有效遮罩"));
    }
    Ok(mask)
}

pub async fn owned(
    db: &Database,
    user: &str,
    media: &Value,
    kind: &str,
) -> Result<Option<ResourceRow>> {
    let key = field(media, "storageKey");
    let rid = field(media, "resourceId");
    let id = if key.is_empty() {
        rid
    } else {
        key.strip_prefix("resource:").unwrap_or(key).trim()
    };
    if (key.starts_with("resource:") && id.is_empty())
        || (!rid.is_empty() && rid != id)
        || (!media["storageKey"].is_null() && !media["storageKey"].is_string())
        || (!media["resourceId"].is_null() && !media["resourceId"].is_string())
    {
        return Err(invalid());
    }
    if id.is_empty() {
        return Ok(None);
    }
    if user.trim().is_empty() {
        return Err(invalid());
    }
    let row = repo::get_resource(db.pool(), user, id)
        .await
        .map_err(AppError::internal)?
        .filter(|r| {
            r.status == "ready"
                && r.user_id == user
                && r.kind == kind
                && r.size > 0
                && matches!(r.provider.as_str(), "local" | "s3" | "")
                && !r.object_key.trim().is_empty()
        })
        .ok_or_else(invalid)?;
    Ok(Some(row))
}

const GROUPS: [(&str, &str, &str); 3] = [
    ("referenceImages", "images", "image"),
    ("referenceVideos", "videos", "video"),
    ("referenceAudios", "audios", "audio"),
];

fn populated(value: &Value) -> bool {
    !value.is_null() && value.as_array().is_none_or(|items| !items.is_empty())
}

fn active_group(input: &Value, web: &'static str, wire: &'static str) -> Result<&'static str> {
    if populated(&input[wire]) {
        if populated(&input[web]) {
            return Err(AppError::bad_request("同一参考素材不能同时提交两组来源"));
        }
        return Ok(wire);
    }
    Ok(web)
}

/// 旧协议直接传 images/videos/audios。执行副本只留一套字段，避免插件取到未经检查的并行数组。
pub(super) fn normalize(input: &mut Value) -> Result<()> {
    for (web, wire, _) in GROUPS {
        let source = active_group(input, web, wire)?;
        if let Some(value) = input.as_object_mut().and_then(|map| map.remove(wire))
            && source == wire
        {
            input[web] = value;
        }
    }
    Ok(())
}

fn error(reason: &'static str, message: &str) -> AppError {
    AppError::bad_request(message).with_reason(ErrorReason::Custom(reason.into()))
}
fn storage_error() -> AppError {
    error(
        "reference_upload_failed",
        "参考素材对象存储不可用，请核对存储设置或改用可访问的 HTTPS 链接",
    )
}

fn choices(input: &Value) -> Result<BTreeMap<String, MediaTransport>> {
    if input.is_null() {
        return Ok(BTreeMap::new());
    }
    let invalid = || {
        error(
            "invalid_reference_transport",
            "参考素材传输方式无效，请重新选择",
        )
    };
    let choices = serde_json::from_value::<BTreeMap<String, MediaTransport>>(input.clone())
        .map_err(|_| invalid())?;
    if choices
        .keys()
        .any(|kind| !matches!(kind.as_str(), "image" | "video" | "audio"))
    {
        return Err(invalid());
    }
    Ok(choices)
}

pub fn has_references(input: &Value) -> bool {
    !input["mask"].is_null()
        || GROUPS
            .iter()
            .any(|(name, alias, _)| populated(&input[*name]) || populated(&input[*alias]))
}

#[derive(Copy, Clone)]
struct Position {
    group: &'static str,
    kind: &'static str,
    index: usize,
    mask: bool,
}
impl Position {
    fn all(input: &Value) -> Result<Vec<Self>> {
        let mut slots = vec![];
        for (web, wire, kind) in GROUPS {
            let group = active_group(input, web, wire)?;
            if input[group].is_null() {
                continue;
            }
            let items = input[group].as_array().ok_or_else(invalid)?;
            for (index, item) in items.iter().enumerate() {
                let mask = field(item, "role") == "mask";
                if mask && kind != "image" {
                    return Err(invalid());
                }
                slots.push(Self {
                    group,
                    kind,
                    index,
                    mask,
                });
            }
        }
        if !input["mask"].is_null() {
            slots.push(Self {
                group: "mask",
                kind: "image",
                index: 0,
                mask: true,
            });
        }
        Ok(slots)
    }
    fn get(self, input: &Value) -> &Value {
        if self.group == "mask" {
            &input["mask"]
        } else {
            &input[self.group][self.index]
        }
    }
    fn take(self, input: &mut Value) -> &mut Value {
        if self.group == "mask" {
            &mut input["mask"]
        } else {
            &mut input[self.group][self.index]
        }
    }
    fn label(self) -> String {
        if self.mask {
            return "遮罩".into();
        }
        let kind = match self.kind {
            "image" => "图片",
            "video" => "视频",
            _ => "音频",
        };
        format!("参考{kind} {}", self.index + 1)
    }
    fn invalid(self) -> AppError {
        AppError::bad_request(format!(
            "{}不可用，请重新选择当前工作区的素材",
            self.label()
        ))
    }
}

fn supplied(media: &Value) -> &str {
    if let Some(raw) = media.as_str() {
        return raw.trim();
    }
    ["url", "value", "dataUrl", "dataURL"]
        .into_iter()
        .map(|key| field(media, key))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}
fn clean_remote(value: &str, https_only: bool) -> bool {
    Url::parse(value).is_ok_and(|url| {
        (url.scheme() == "https" || (!https_only && url.scheme() == "http"))
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

struct Slot {
    pos: Position,
    row: Option<ResourceRow>,
    transport: MediaTransport,
    ark_auto: bool,
}

#[derive(Default)]
pub(super) struct Plan {
    slots: Vec<Slot>,
    storage: Option<ReferenceStorageConfig>,
}

impl Plan {
    fn storage(&mut self, dir: &Path) -> Result<&ReferenceStorageConfig> {
        if self.storage.is_none() {
            self.storage = Some(r2::load_config(dir).map_err(|_| storage_error())?);
        }
        self.storage.as_ref().ok_or_else(storage_error)
    }

    pub(super) async fn inspect(
        db: &Database,
        user: &str,
        registry: &PluginRegistry,
        kind: &str,
        provider: &ResolvedTaskProvider,
        input: &Value,
    ) -> Result<Self> {
        let mut plan = Self::default();
        let mut transports = choices(&provider.reference_transport)?;
        // 已保存渠道与本次请求任何一方指定只用链接，都不能因另一端的旧配置上传本地字节。
        if provider.provider_label != "beeftv" {
            for (kind, mode) in choices(&input["config"]["referenceMediaTransport"])? {
                if mode == MediaTransport::Link {
                    transports.insert(kind, mode);
                }
            }
        }
        if !has_references(input) {
            return Ok(plan);
        }
        let editing = image_mask(input)?.is_some();
        if editing && kind != "image" {
            return Err(AppError::bad_request("遮罩只能用于图片编辑"));
        }
        let protocol = provider.protocol(kind);
        let contract = registry
            .reference_contract(protocol, &provider.base_url)
            .map_err(AppError::bad_request)?;
        let ark = kind == "video" && contract.ark;
        let mut blocked = Vec::new();
        for pos in Position::all(input)? {
            let media = pos.get(input);
            let selected = transports.get(pos.kind).copied().unwrap_or_default();
            if contract.byteplus && pos.kind == "video" && selected == MediaTransport::Inline {
                return Err(error(
                    "invalid_reference_transport",
                    "BytePlus 参考视频不能直接传素材，请使用 HTTPS 链接或素材 ID",
                ));
            }
            let transport = contract.transport(pos.kind, pos.mask, editing, selected);
            let row = owned(db, user, media, pos.kind)
                .await
                .map_err(|_| pos.invalid())?;
            let raw = supplied(media);
            let asset = ark && raw.strip_prefix("asset://").is_some_and(valid_id);
            if row.is_some() && asset {
                return Err(pos.invalid());
            }
            let remote = matches!(transport, MediaTransport::Url | MediaTransport::Link);
            if remote {
                let allowed = match row.as_ref() {
                    None => clean_remote(raw, true) || asset,
                    Some(_) if transport == MediaTransport::Link => false,
                    Some(_) => plan.storage(db.data_dir())?.enabled,
                };
                if !allowed {
                    blocked.push(pos);
                    continue;
                }
            } else if row.is_none()
                && !asset
                && !clean_remote(raw, false)
                && !valid_data(raw, pos.kind)
            {
                return Err(pos.invalid());
            }
            if let Some(old) = row.as_ref().filter(|r| r.provider == "s3") {
                r2::validate_binding(
                    plan.storage(db.data_dir())?,
                    &old.endpoint,
                    &old.bucket,
                    &old.object_key,
                )
                .map_err(|_| storage_error())?;
            }
            if !matches!(media, Value::String(_) | Value::Object(_)) {
                return Err(pos.invalid());
            }
            plan.slots.push(Slot {
                pos,
                row,
                transport,
                ark_auto: ark && transport == MediaTransport::Auto,
            });
        }
        if !blocked.is_empty() {
            let labels = blocked
                .iter()
                .map(|slot| slot.label())
                .collect::<Vec<_>>()
                .join("、");
            let required = blocked
                .iter()
                .map(|p| json!({"kind":p.kind,"index":p.index,"mask":p.mask}))
                .collect::<Vec<_>>();
            let message = if contract.byteplus {
                format!("BytePlus 无法直接使用{labels}，请提供可访问的 HTTPS 链接或方舟素材 ID")
            } else {
                format!("当前渠道需要在线素材链接，请为{labels}填写可访问的 HTTPS 链接")
            };
            return Err(
                error("reference_media_requires_url", &message).with_details(BTreeMap::from([(
                    "requiredReferences".to_string(),
                    Value::Array(required),
                )])),
            );
        }
        Ok(plan)
    }
}

fn valid_data(raw: &str, kind: &str) -> bool {
    raw.strip_prefix("data:")
        .and_then(|data| data.split_once(','))
        .is_some_and(|(head, body)| {
            !body.is_empty() && head.starts_with(&format!("{kind}/")) && head.ends_with(";base64")
        })
}

/// 与 worker 共用渠道选择及传输规则，只有未入队的请求才返回可安全补链接的错误。
pub async fn admit(
    db: &Database,
    registry: &PluginRegistry,
    user: &str,
    task_type: &str,
    provider: &str,
    model: &str,
    input: &Value,
) -> Result<()> {
    if field(&input["config"], "credentialRef") == "beeftv" {
        return Ok(());
    }
    if !has_references(input) {
        choices(&input["config"]["referenceMediaTransport"])?;
        return Ok(());
    }
    let kind = channel::normalize_task_mode(task_type, input);
    let request = channel::Selection {
        user_id: user,
        provider,
        model,
        task_type,
    };
    let selected = channel::resolve(db, request, input, None)
        .await
        .map_err(|_| AppError::bad_request("无法核对参考素材的模型渠道，请重新选择渠道"))?;
    Plan::inspect(db, user, registry, &kind, &selected, input).await?;
    Ok(())
}
