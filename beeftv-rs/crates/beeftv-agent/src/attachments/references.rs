use super::*;
use beeftv_db::{models::AssetRow, repo};
use checks::{id, related};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Attachment {
    pub resource_id: String,
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub bytes: u64,
    pub purpose: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asset_id: String,
}

impl Attachment {
    fn parse(raw: &Value) -> Result<Self> {
        let invalid = || AppError::bad_request("请指定已保存的图片、视频或音频及其用途和来源");
        let item: Self = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
        id(&item.resource_id)?;
        if item.name.len() > 512
            || item.name.chars().any(char::is_control)
            || item.node_id.is_empty() == item.asset_id.is_empty()
            || !matches!(item.kind.as_str(), "image" | "video" | "audio")
            || !matches!(
                item.purpose.as_str(),
                "analysis"
                    | "character"
                    | "scene"
                    | "style"
                    | "motion"
                    | "first-frame"
                    | "last-frame"
                    | "rhythm"
                    | "sound"
            )
        {
            return Err(invalid());
        }
        validate_message(&item.name)?;
        if [item.start, item.end]
            .into_iter()
            .flatten()
            .any(|s| !(0.0..=86_400.0).contains(&s))
            || item.end.is_some_and(|end| end <= item.start.unwrap_or(0.0))
            || (item.kind == "image" && (item.start.is_some() || item.end.is_some()))
        {
            return Err(AppError::bad_request("素材片段时间无效"));
        }
        Ok(item)
    }
}

struct Asset {
    row: AssetRow,
    payload: Value,
}

impl Asset {
    fn reference(&self) -> Result<Value> {
        validate_message(&self.row.title)?;
        let mut view =
            json!({"kind":"asset","id":self.row.id,"title":self.row.title,"type":self.row.kind});
        for (field, path) in [
            ("content", "/data/content"),
            ("description", "/data/description"),
            ("note", "/note"),
            ("prompt", "/metadata/prompt"),
        ] {
            if field == "content" && self.row.kind != "text" {
                continue;
            }
            if let Some(text) = self
                .payload
                .pointer(path)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                validate_message(text)?;
                view[field] = json!(text);
            }
        }
        if self.row.kind == "text" && view["content"].is_null() {
            return Err(AppError::bad_request("引用的文字素材没有可读取的正文"));
        }
        Ok(view)
    }
}

async fn asset<'a>(
    ops: &WorkspaceOps,
    cache: &'a mut HashMap<String, Asset>,
    key: &str,
) -> Result<&'a Asset> {
    let entry = cache.entry(id(key)?.to_owned());
    Ok(match entry {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            let row = repo::get_asset(ops.db().pool(), ops.workspace_id(), key)
                .await
                .map_err(AppError::internal)?
                .filter(|r| !matches!(r.status.as_str(), "deleted" | "trash"))
                .ok_or_else(|| AppError::forbidden("引用的素材不存在或不属于当前工作区"))?;
            let payload = serde_json::from_str(&row.payload_json)
                .map_err(|_| AppError::bad_request("素材引用无法读取"))?;
            entry.insert(Asset { row, payload })
        }
    })
}

async fn canvas(ops: &WorkspaceOps, key: &str) -> Result<(String, Value)> {
    let canvas = ops.get_canvas_raw_json(id(key)?).await?;
    let doc = serde_json::from_str(&canvas.payload_json)
        .map_err(|_| AppError::bad_request("引用的画布无法读取"))?;
    Ok((canvas.title, doc))
}

fn canvas_reference(key: &str, title: &str, doc: &Value) -> Result<Value> {
    validate_message(title)?;
    let mut nodes = Vec::new();
    let mut budget = 0;
    for item in doc["nodes"].as_array().into_iter().flatten() {
        let mut node = json!({});
        for (field, path) in [
            ("id", "/id"),
            ("type", "/type"),
            ("title", "/title"),
            ("prompt", "/metadata/prompt"),
            ("content", "/metadata/content"),
        ] {
            if field == "content" && item["type"] != "text" {
                continue;
            }
            if let Some(value) = item
                .pointer(path)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                validate_message(value)?;
                budget += value.len();
                if budget > MAX_TEXT {
                    return Err(AppError::bad_request("参考画布正文过长，请缩小引用范围"));
                }
                node[field] = json!(value);
            }
        }
        nodes.push(node);
    }
    let mut links = vec![];
    for edge in doc["connections"].as_array().into_iter().flatten() {
        if let (Some(from), Some(to)) = (edge["fromNodeId"].as_str(), edge["toNodeId"].as_str()) {
            validate_message(from)?;
            validate_message(to)?;
            budget += from.len() + to.len() + 32;
            if budget > MAX_TEXT {
                return Err(AppError::bad_request("参考画布内容过长，请缩小引用范围"));
            }
            links.push(json!({"fromNodeId":from,"toNodeId":to}));
        }
    }
    Ok(json!({"kind":"canvas","id":key,"title":title,"nodes":nodes,"connections":links}))
}

fn reference(raw: &Value) -> Result<(String, String)> {
    let invalid = || AppError::bad_request("参考资料只允许工作区素材或画布编号");
    raw.as_object()
        .filter(|obj| obj.len() == 2)
        .ok_or_else(invalid)?;
    let kind = raw["kind"]
        .as_str()
        .map(str::trim)
        .filter(|v| matches!(*v, "asset" | "canvas"))
        .ok_or_else(invalid)?;
    let key = id(raw["id"].as_str().ok_or_else(invalid)?.trim())?;
    Ok((kind.to_owned(), key.to_owned()))
}

pub async fn prepare(
    ops: &WorkspaceOps,
    canvas_id: &str,
    attachments: &[Value],
    references: &[Value],
) -> Result<Prepared> {
    let mut ready = Prepared {
        workspace: Some(ops.workspace_id().to_owned()),
        canvas: Some(canvas_id.to_owned()),
        ..Default::default()
    };
    if attachments.is_empty() && references.is_empty() {
        return Ok(ready);
    }
    let too_many = || AppError::bad_request("每次最多添加 16 个附件、引用 16 项资料");
    if attachments.len() > 16 || references.len() > 16 {
        return Err(too_many());
    }
    let (title, doc) = canvas(ops, canvas_id).await?;
    let mut extra = references
        .iter()
        .map(reference)
        .collect::<Result<Vec<_>>>()?;
    let mut cache = HashMap::new();
    let mut attached = HashSet::new();
    let mut explicit_assets = HashSet::new();
    let mut verified = Vec::new();
    for raw in attachments {
        let mut item = Attachment::parse(raw)?;
        let denied = || AppError::forbidden("素材与指定的节点或资产不匹配");
        let mut ids = vec![];
        if !item.node_id.is_empty() {
            id(&item.node_id)?;
            let mut matches = doc["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|node| node["id"] == item.node_id);
            let node = matches.next().ok_or_else(denied)?;
            if matches.next().is_some()
                || node["type"].as_str().is_some_and(|kind| {
                    matches!(kind, "image" | "audio" | "video") && kind != item.kind
                })
            {
                return Err(denied());
            }
            related(node, &mut ids);
            if item.name.is_empty() {
                item.name = node["title"].as_str().unwrap_or_default().to_owned();
            }
        } else {
            let value = asset(ops, &mut cache, &item.asset_id).await?;
            if value.row.kind != item.kind {
                return Err(denied());
            }
            related(
                value.payload.get("data").unwrap_or(&value.payload),
                &mut ids,
            );
            if item.name.is_empty() {
                item.name = value.row.title.clone()
            }
            explicit_assets.insert(item.asset_id.clone());
            if !extra
                .iter()
                .any(|(kind, key)| kind == "asset" && key == &item.asset_id)
            {
                extra.push(("asset".to_owned(), item.asset_id.clone()));
            }
        }
        if !ids.contains(&item.resource_id.as_str()) {
            return Err(denied());
        }
        attached.insert(item.resource_id.clone());
        verified.push((item, true));
    }
    if extra.len() > 16 {
        return Err(too_many());
    }
    let mut seen = HashSet::new();
    for (kind, key) in extra {
        if !seen.insert((kind.clone(), key.clone())) {
            continue;
        }
        let view = if kind == "canvas" {
            if key == canvas_id {
                canvas_reference(&key, &title, &doc)?
            } else {
                let (title, other) = canvas(ops, &key).await?;
                canvas_reference(&key, &title, &other)?
            }
        } else {
            let value = asset(ops, &mut cache, &key).await?;
            if !explicit_assets.contains(&key)
                && matches!(value.row.kind.as_str(), "image" | "video" | "audio")
            {
                let mut ids = vec![];
                related(
                    value.payload.get("data").unwrap_or(&value.payload),
                    &mut ids,
                );
                if ids.len() != 1 {
                    return Err(AppError::bad_request(
                        "请从素材库重新选择有唯一原文件的素材",
                    ));
                }
                let rid = ids[0].to_owned();
                if attached.insert(rid.clone()) {
                    verified.push((
                        Attachment {
                            resource_id: rid,
                            asset_id: key.clone(),
                            kind: value.row.kind.clone(),
                            purpose: "analysis".into(),
                            name: value.row.title.clone(),
                            ..Default::default()
                        },
                        false,
                    ));
                }
            }
            value.reference()?
        };
        ready.text(format!("只读引用 @[{kind}:{key}]：{view}"))?;
        ready.references.push(json!({"kind":kind,"id":key}));
    }
    drop(cache);
    drop(doc);
    for (item, explicit) in verified {
        media::add(ops, &mut ready, item, explicit).await?;
    }
    Ok(ready)
}
