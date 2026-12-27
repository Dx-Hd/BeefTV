//! Resolve only references already bound to the current canvas. Never accept
//! caller-supplied metadata as proof that an asset or a resource is owned.
use super::*;
use crate::routes_timeline::{keep, output};
use beeftv_core::timeline;
use std::collections::{BTreeMap, HashMap};

fn invalid(msg: &str) -> ApiError {
    issue(400, "invalid_timeline", msg)
}
fn denied() -> ApiError {
    issue(
        403,
        "timeline_source_not_authorized",
        "时间线只能使用当前画布已关联的资源",
    )
}

fn direct_id(clip: &Value) -> Option<&str> {
    text(&clip["directMedia"], "storageKey")
        .strip_prefix("resource:")
        .filter(|id| {
            !id.is_empty()
                && *id == id.trim()
                && !id.contains([':', '/', '\\', '?', '#'])
                && !id.chars().any(char::is_control)
        })
}

fn saved_project(src: &Value, previous: &Value) -> Result<Value> {
    let mut result = keep(src, &["version", "durationMs", "updatedAt"]);
    let tracks = src["tracks"]
        .as_array()
        .ok_or_else(|| invalid("时间线轨道格式无效"))?;
    let clips = src["clips"]
        .as_array()
        .ok_or_else(|| invalid("画布缺少时间线片段"))?;
    result["tracks"] = Value::Array(
        tracks
            .iter()
            .map(|t| {
                keep(
                    t,
                    &["id", "kind", "visible", "muted", "label", "order", "locked"],
                )
            })
            .collect(),
    );
    result["clips"] = Value::Array(
        clips
            .iter()
            .map(|c| {
                keep(
                    c,
                    &[
                        "id",
                        "kind",
                        "nodeId",
                        "trackId",
                        "startMs",
                        "durationMs",
                        "sourceStartMs",
                        "sourceDurationMs",
                        "volume",
                        "fadeInMs",
                        "fadeOutMs",
                        "text",
                        "title",
                        "subtitleEntryIndex",
                        "directMedia",
                    ],
                )
            })
            .collect(),
    );
    if result["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .chain(result["clips"].as_array().unwrap())
        .chain([&result])
        .any(|item| {
            item.as_object().unwrap().iter().any(|(k, v)| {
                !matches!(k.as_str(), "tracks" | "clips" | "directMedia")
                    && (v.is_object() || v.is_array())
            })
        })
    {
        return Err(invalid("时间线片段或轨道字段格式无效"));
    }
    match src.get("output") {
        Some(Value::Null) => {}
        Some(val) if val.is_object() => result["output"] = output(val),
        Some(_) => return Err(invalid("输出设置必须是对象或 null")),
        None => {
            let val = &previous["output"];
            if val.is_object() && timeline::output(&json!({"options":val})).is_ok() {
                result["output"] = output(val);
            }
        }
    }
    Ok(result)
}

#[derive(Default)]
struct Links {
    nodes: HashMap<String, BTreeSet<String>>,
    assets: HashMap<String, String>,
    saved: HashMap<String, String>,
}
impl Links {
    fn read(doc: &Value) -> Self {
        let mut links = Self::default();
        for node in doc["nodes"].as_array().into_iter().flatten() {
            let ids = queries::resource_ids(node);
            let asset = text(&node["metadata"], "assetId");
            for id in &ids {
                let value = links.assets.entry(id.clone()).or_default();
                if !asset.is_empty() {
                    *value = asset.into()
                }
            }
            links.nodes.insert(text(node, "id").into(), ids);
        }
        for clip in doc["timeline"]["clips"].as_array().into_iter().flatten() {
            if let Some(rid) = direct_id(clip) {
                let asset = text(&clip["directMedia"], "assetId");
                let value = links.assets.entry(rid.into()).or_default();
                if !asset.is_empty() {
                    *value = asset.into()
                }
                let node = text(clip, "nodeId");
                // Direct imports use their clip ID or asset:<id> as a UI-only node ID.
                if !node.is_empty() && (node == text(clip, "id") || node.starts_with("asset:")) {
                    links.saved.insert(node.into(), rid.into());
                }
            }
        }
        links
    }

    fn resolve<'a>(&'a self, clip: &'a Value, refresh: bool) -> Result<(&'a str, &'a str)> {
        let node = text(clip, "nodeId");
        let direct = if refresh || clip["directMedia"].is_null() {
            None
        } else {
            Some(direct_id(clip).ok_or_else(denied)?)
        };
        let rid = if node.is_empty() {
            direct.ok_or_else(|| {
                issue(
                    400,
                    "timeline_resource_required",
                    "时间线片段需要节点或资源引用",
                )
            })?
        } else if let Some(ids) = self.nodes.get(node) {
            match direct {
                Some(rid) if ids.contains(rid) => rid,
                Some(_) => return Err(denied()),
                None if ids.len() == 1 => ids.first().unwrap().as_str(),
                None => {
                    return Err(issue(
                        400,
                        "timeline_resource_required",
                        "时间线节点须明确关联一个资源",
                    ));
                }
            }
        } else {
            direct
                .filter(|rid| self.saved.get(node).is_some_and(|saved| saved == rid))
                .ok_or_else(|| issue(403, "node_not_in_canvas", "时间线节点不属于当前画布"))?
        };
        let asset = self.assets.get(rid).ok_or_else(denied)?;
        if asset.is_empty() {
            return Err(issue(
                412,
                "timeline_asset_not_linked",
                "请先将时间线素材关联到素材库",
            ));
        }
        Ok((rid, asset))
    }
}

pub(super) async fn resolve(s: &AppState, doc: &Value, p: &Value) -> Result<Value> {
    if p.get("timeline").is_some() == p.get("refreshNodeIds").is_some() {
        return Err(invalid("timeline 与 refreshNodeIds 应二选一"));
    }
    let previous = &doc["timeline"];
    let mut targets = BTreeSet::new();
    let refresh = p.get("refreshNodeIds").is_some();
    let mut result = if refresh {
        let ids = p["refreshNodeIds"]
            .as_array()
            .filter(|v| (1..=50).contains(&v.len()))
            .ok_or_else(|| invalid("请选择 1 至 50 个需要刷新的节点"))?;
        for id in ids {
            let id = id
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| invalid("节点标识为空"))?;
            if !targets.insert(id) {
                return Err(invalid("刷新列表有重复节点"));
            }
        }
        previous.clone()
    } else {
        saved_project(&p["timeline"], previous)?
    };
    let links = Links::read(doc);
    let mut found = BTreeSet::new();
    let mut sources = BTreeMap::new();
    let mut checked = result.clone();
    let clips = checked["clips"]
        .as_array_mut()
        .ok_or_else(|| invalid("当前画布没有可用的时间线"))?;
    for (index, clip) in clips.iter_mut().enumerate() {
        let kind = text(clip, "kind");
        if kind == "subtitle" {
            if !refresh {
                result["clips"][index]
                    .as_object_mut()
                    .unwrap()
                    .remove("directMedia");
            }
            continue;
        }
        let node = text(clip, "nodeId");
        let selected = targets.contains(node);
        if selected {
            found.insert(node.to_owned());
        }
        let (rid, asset) = links.resolve(clip, selected)?;
        if !sources.contains_key(rid) {
            let row = queries::asset(s, asset).await?;
            let payload = serde_json::from_str::<Value>(&row.payload_json).map_err(|_| denied())?;
            if !queries::resource_ids(&payload).contains(rid) {
                return Err(issue(
                    403,
                    "timeline_asset_not_linked",
                    "素材和资源引用不匹配",
                ));
            }
            let r = queries::ready(s, rid).await?;
            let mime = r.mime_type.split('/').next().unwrap_or_default();
            if !matches!(mime, "video" | "image" | "audio") || mime != r.kind {
                return Err(issue(
                    400,
                    "timeline_source_kind",
                    "素材类型与已保存文件不一致",
                ));
            }
            sources.insert(
                rid.to_owned(),
                json!({"id":rid,"kind":r.kind,"durationMs":r.duration_ms}),
            );
        }
        let actual = &sources[rid]["kind"];
        if actual != kind && !(kind == "audio" && actual == "video") {
            return Err(issue(
                400,
                "timeline_source_kind",
                "时间线片段与素材类型不匹配",
            ));
        }
        let resolved =
            json!({"id":rid,"assetId":asset,"kind":actual,"storageKey":format!("resource:{rid}")});
        if !refresh || selected {
            result["clips"][index]["directMedia"] = resolved.clone();
        }
        // Resolve the compile-time metadata by the canonical resource, even if
        // a node happens to have the same identifier as a different resource.
        clip["nodeId"] = Value::Null;
        clip["directMedia"] = resolved;
    }
    if targets.len() != found.len() {
        return Err(issue(
            400,
            "timeline_node_not_used",
            "指定的节点不在时间线媒体片段中",
        ));
    }
    timeline::compile(
        &json!({"timeline":checked,"sources":sources.into_values().collect::<Vec<_>>() }),
    )
    .map_err(invalid)?;
    Ok(result)
}
