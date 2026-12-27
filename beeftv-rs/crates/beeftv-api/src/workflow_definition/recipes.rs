//! 配方与模板分开保存。仅把可编辑参数公开给客户端，运行时重新从当前工作区渠道取凭据。
use super::{catalog::Choices, *};
use beeftv_core::{crypto, model_config};
use beeftv_db::repo::workflow_recipes::{self, Snapshot};
use std::collections::{BTreeSet, HashMap};

const PORTS: [(&str, &str); 3] = [
    ("referenceImages", "image"),
    ("referenceVideos", "video"),
    ("referenceAudios", "audio"),
];
const EDITABLE: [&str; 6] = [
    "size",
    "quality",
    "vquality",
    "videoSeconds",
    "seed",
    "count",
];

fn bad() -> AppError {
    AppError::bad_request("无法读取原任务的完整配方，请使用已成功的标准生成任务")
}
fn changed() -> AppError {
    AppError::conflict("来源渠道、模型或协议已变化，请重新选择模型")
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("").trim()
}
fn decode(s: &AppState, raw: &str) -> Result<Value, AppError> {
    if raw.is_empty() {
        return Ok(json!({}));
    }
    let clear = crypto::decrypt(s.db.data_dir(), raw).map_err(|_| bad())?;
    serde_json::from_str::<Value>(&clear)
        .ok()
        .filter(|v| v.is_object())
        .ok_or_else(bad)
}
fn resource(v: &Value) -> Result<&str, AppError> {
    let mut id = "";
    for key in ["resourceId", "storageKey", "url", "dataUrl", "id"] {
        let raw = text(&v[key]);
        let candidate = raw
            .strip_prefix("resource:")
            .or_else(|| raw.strip_prefix("/api/resources/")?.strip_suffix("/file"))
            .or_else(|| matches!(key, "resourceId" | "storageKey").then_some(raw))
            .unwrap_or_default();
        if candidate.is_empty() {
            continue;
        }
        if !id.is_empty() && id != candidate {
            return Err(bad());
        }
        id = candidate;
    }
    if id.is_empty() {
        return Err(AppError::bad_request(
            "配方引用的素材未持久保存，请重新上传",
        ));
    }
    Ok(id)
}

fn nested_references(v: &Value, refs: &mut BTreeSet<String>) -> Result<(), AppError> {
    match v {
        Value::Array(items) => {
            for item in items {
                nested_references(item, refs)?;
            }
        }
        Value::Object(map) => {
            if let Ok(id) = resource(v) {
                refs.insert(id.to_owned());
            } else if map.contains_key("storageKey") || map.contains_key("resourceId") {
                return Err(bad());
            }
            for (key, child) in map {
                if matches!(
                    key.as_str(),
                    "url" | "dataUrl" | "baseUrl" | "uploadUrl" | "endpoint"
                ) && child.as_str().is_some_and(|raw| {
                    !raw.is_empty()
                        && !raw.starts_with("resource:")
                        && !raw.starts_with("/api/resources/")
                }) {
                    return Err(AppError::bad_request(
                        "配方含无法持久引用的外部链接，请保存素材后重试",
                    ));
                }
                nested_references(child, refs)?;
            }
        }
        _ => {}
    }
    Ok(())
}
async fn owned(
    s: &AppState,
    item: &Value,
    kind: &str,
    ids: &mut BTreeSet<String>,
) -> Result<Value, ApiError> {
    let id = resource(item)?;
    let row = repo::get_resource(s.db.pool(), &s.workspace_id, id)
        .await?
        .filter(|r| r.status == "ready" && r.kind == kind)
        .ok_or_else(|| AppError::not_found("工作流参考素材已不存在或无权访问"))?;
    ids.insert(id.to_owned());
    let mut clean = json!({"resourceId":id,"storageKey":format!("resource:{id}"),"mimeType":row.mime_type,
        "width":row.width,"height":row.height,"durationMs":row.duration_ms,"bytes":row.size});
    for key in ["id", "name", "role"] {
        if let Some(v) = item[key]
            .as_str()
            .filter(|v| v.len() <= 256 && !v.contains("://"))
        {
            clean[key] = json!(v);
        }
    }
    Ok(clean)
}
fn project(config: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for k in keys {
        if let Some(v) = config.get(*k).filter(|v| !v.is_null()) {
            out[*k] = v.clone();
        }
    }
    model_config::hide(&mut out);
    out
}

fn editor_fields(node: &mut Value, r: &Value) {
    if !node.is_object() {
        return;
    }
    if !node["config"].is_object() {
        node["config"] = json!({});
    }
    let input = &r["Request"]["input"];
    let cfg = &input["config"];
    let channel = text(&r["ChannelID"]).trim_start_matches('@');
    let model = text(&cfg["model"]);
    if !channel.is_empty() && !model.is_empty() {
        node["config"]["modelOption"] = json!(format!("{channel}::{model}"));
    }
    node["config"]["prompt"] = input
        .get("prompt")
        .unwrap_or(&r["Request"]["prompt"])
        .clone();
    for key in EDITABLE {
        if key == "vquality" && node["mediaType"] != "video"
            || key == "count" && node["mediaType"] != "image"
        {
            continue;
        }
        if let Some(v) = cfg
            .get(key)
            .filter(|value| value.is_string() || value.is_number())
        {
            let v = if matches!(key, "videoSeconds" | "seed" | "count") && v.is_string() {
                let Ok(n) = text(v).parse::<f64>() else {
                    continue;
                };
                if !n.is_finite() {
                    continue;
                }
                if n.fract() == 0.0 {
                    json!(n as i64)
                } else {
                    json!(n)
                }
            } else {
                v.clone()
            };
            node["config"][key] = v;
        }
    }
}
pub(crate) fn editor(s: &AppState, definition: &mut Value, cipher: &str) -> Result<(), AppError> {
    let all = decode(s, cipher)?;
    for n in definition["nodes"].as_array_mut().into_iter().flatten() {
        if let Some(r) = all.get(text(&n["id"])) {
            editor_fields(n, r);
        }
    }
    Ok(())
}

async fn original_task(s: &AppState, task_id: &str, kind: &str) -> Result<Value, ApiError> {
    let task = repo::get_task(s.db.pool(), &s.workspace_id, task_id)
        .await?
        .ok_or_else(|| AppError::not_found("原任务不存在或无权访问"))?;
    if task.status != "succeeded"
        || task
            .task_type
            .strip_prefix("canvas_")
            .unwrap_or(&task.task_type)
            != kind
        || beeftv_tasks::worker::team_media::is_personal_upscale(&task)
    {
        return Err(bad().into());
    }
    let input =
        if let Some(raw) = workflow_recipes::source(s.db.pool(), &s.workspace_id, task_id).await? {
            decode(s, &raw)?
        } else {
            serde_json::from_str(&task.input_json).map_err(|_| bad())?
        };
    let result: Value = serde_json::from_str(&task.result_json).map_err(|_| bad())?;
    if input["mode"] != kind
        || !input["config"].is_object()
        || !input["agentRequests"].is_null()
        || !input["tools"].is_null()
        || !input["upscale"].is_null()
    {
        return Err(bad().into());
    }
    let count = ["images", "outputs"]
        .iter()
        .filter_map(|k| result[k].as_array().map(Vec::len))
        .max()
        .unwrap_or_default();
    if kind != "image" && count > 1 {
        return Err(AppError::bad_request("此类工作流只支持单个生成结果").into());
    }
    Ok(
        json!({"OutputCount":count,"Request":{"type":task.task_type,"operation":task.operation,
       "prompt":task.prompt,"provider":task.provider,"model":task.model,"input":input}}),
    )
}

fn selection<'a>(
    choices: &'a Choices,
    kind: &str,
    original: &Value,
    requested: &str,
) -> Result<(&'a Value, bool), AppError> {
    let cfg = &original["Request"]["input"]["config"];
    let outer = text(&original["Request"]["model"]);
    let name = text(&cfg["model"]);
    let name = if name.is_empty() { outer } else { name };
    let model = name.split_once("::").map_or(name, |(_, v)| v);
    let mut ch = text(&original["ChannelID"]).trim_start_matches('@');
    if ch.is_empty() {
        ch = text(&cfg["channelId"]);
    }
    if ch.is_empty() {
        ch = outer.split_once("::").map_or("", |(ch, _)| ch);
    }
    if cfg["credentialRef"] == "beeftv" {
        ch = "beeftv";
    }
    let chosen = if requested.is_empty() {
        if ch.is_empty() {
            choices.unique(kind, model)
        } else {
            choices.find(kind, &format!("{ch}::{model}"), false)
        }
    } else {
        choices.find(kind, requested, false)
    }
    .ok_or_else(changed)?;
    let (channel, selected) = text(&chosen["modelKey"])
        .split_once("::")
        .ok_or_else(changed)?;
    let edited = selected != model || (!ch.is_empty() && channel != ch);
    let protocol = text(&cfg["interfaceType"]);
    if !edited && !protocol.is_empty() && chosen["protocol"] != protocol {
        return Err(changed());
    }
    Ok((chosen, edited))
}

struct Compiler<'a> {
    state: &'a AppState,
    choices: Choices,
    references: BTreeSet<String>,
    previous: Value,
    prior: Value,
    graph: Value,
}

impl Compiler<'_> {
    async fn freeze(&mut self, node: &mut Value, kind: &str) -> Result<Option<Value>, ApiError> {
        let id = text(&node["id"]).to_owned();
        let source = text(&node["sourceTaskId"]);
        let original = if self.prior["nodes"].as_array().is_some_and(|nodes| {
            nodes.iter().any(|n| {
                n["id"] == id && n["mediaType"] == kind && text(&n["sourceTaskId"]) == source
            })
        }) {
            self.previous.get(&id)
        } else {
            None
        };
        let chosen = text(&node["config"]["modelOption"]);
        let fresh;
        let recipe = if let Some(v) = original {
            v
        } else if !source.is_empty() {
            fresh = original_task(self.state, source, kind).await?;
            &fresh
        } else {
            if !chosen.is_empty() && self.choices.find(kind, chosen, false).is_none() {
                return Err(changed().into());
            }
            return Ok(None);
        };
        let req = &recipe["Request"];
        let old = &req["input"];
        if old["mode"] != kind || !old["config"].is_object() {
            return Err(bad().into());
        }
        let (model, edited) = selection(&self.choices, kind, recipe, chosen)?;
        let (channel, name) = text(&model["modelKey"])
            .split_once("::")
            .ok_or_else(changed)?;
        let mut cfg = project(
            &old["config"],
            &[
                "size",
                "quality",
                "vquality",
                "videoSeconds",
                "seed",
                "count",
                "systemPrompt",
                "transparentBackground",
                "seedreamMode",
                "seedreamMaxImages",
                "seedreamOutputFormat",
                "seedreamOptimize",
                "seedreamWatermark",
                "videoGenerateAudio",
                "videoWatermark",
                "videoDraft",
                "videoReturnLastFrame",
                "videoArkPrivateAssetUpload",
                "audioVoice",
                "audioFormat",
                "audioSpeed",
                "audioPitch",
                "audioVolume",
                "audioInstructions",
                "temperature",
                "topP",
                "maxOutputTokens",
                "generateAudio",
                "watermark",
            ],
        );
        for key in EDITABLE {
            if let Some(value) = node["config"].get(key) {
                cfg[key] = if cfg[key].is_string() && value.is_number() {
                    json!(value.to_string())
                } else {
                    value.clone()
                };
            }
        }
        cfg["channelId"] = json!(channel);
        cfg["model"] = json!(name);
        cfg["interfaceType"] = model["protocol"].clone();
        if channel == "beeftv" {
            cfg["credentialRef"] = json!(channel);
        }
        let prompt = node["config"]["prompt"]
            .as_str()
            .or_else(|| old["prompt"].as_str().filter(|v| !v.is_empty()))
            .or_else(|| req["prompt"].as_str())
            .unwrap_or_default();
        let metadata = project(
            &old["metadata"],
            &[
                "videoStartFrameNodeId",
                "videoEndFrameNodeId",
                "videoMiddleFrameNodeId",
                "videoMiddleFrameTime",
                "videoReferenceOrder",
                "videoEditOperation",
                "videoDraftTaskId",
                "videoH3Options",
                "returnLastFrame",
                "audioOperation",
                "audioLyrics",
                "audioLyricsOptimizer",
                "audioIsInstrumental",
                "audioVoice",
                "audioStyle",
            ],
        );
        let mut input = json!({"mode":kind,"config":cfg,"prompt":prompt,"metadata":metadata});
        if !edited
            && let Some(options) = old["metadata"]["providerOptions"]
                .get(text(&model["protocol"]))
                .filter(|v| v.is_object())
        {
            let mut safe = options.clone();
            model_config::hide(&mut safe);
            input["metadata"]["providerOptions"][text(&model["protocol"])] = safe;
        }
        nested_references(&input["metadata"], &mut self.references)?;
        for key in ["textOptions", "textHistory", "capabilityOptions"] {
            if let Some(v) = old.get(key).filter(|v| !v.is_null()) {
                input[key] = v.clone();
                model_config::hide(&mut input[key]);
                nested_references(&input[key], &mut self.references)?;
            }
        }
        if !old["mask"].is_null() {
            input["mask"] = owned(self.state, &old["mask"], "image", &mut self.references).await?;
        }
        for (field, media) in PORTS {
            let mut values = Vec::new();
            if let Some(items) = old.get(field).filter(|v| !v.is_null()) {
                for (index, item) in items.as_array().ok_or_else(bad)?.iter().enumerate() {
                    let bound = original.is_some()
                        && recipe["Bindings"].as_array().is_some_and(|a| {
                            a.iter().any(|b| b["Field"] == field && b["Index"] == index)
                        });
                    if bound && resource(item).is_err() {
                        values.push(project(item, &["id", "role"]));
                    } else {
                        values.push(owned(self.state, item, media, &mut self.references).await?);
                    }
                }
            }
            input[field] = Value::Array(values);
        }
        if !text(&node["videoDurationSourceNodeId"]).is_empty() && cfg["videoSeconds"].is_null() {
            return Err(AppError::bad_request("原任务未声明时长参数，不能跟随参考视频").into());
        }
        let bindings = bindings(&self.graph, node, &mut input, recipe)?;
        let mut count = if edited {
            0
        } else {
            recipe["OutputCount"].as_u64().unwrap_or_default()
        };
        if kind == "image" {
            for n in [
                &cfg["count"],
                &old["imageCount"],
                &old["n"],
                &model["capabilityConfig"]["image"]["fixedOutputs"],
            ] {
                count = count.max(image_count(n).unwrap_or_default());
            }
            if count > 1 {
                input["config"]["count"] = json!(count);
            }
        }
        let r = json!({"ChannelID":channel,"OutputCount":count,"Bindings":bindings,
           "VideoDurationSourceNodeID":text(&node["videoDurationSourceNodeId"]),
           "Request":{"type":format!("canvas_{kind}"),"operation":req["operation"],"model":name,
             "prompt":prompt,"provider":channel,"input":input}});
        editor_fields(node, &r);
        Ok(Some(r))
    }
}

fn bindings(
    graph: &Value,
    node: &Value,
    input: &mut Value,
    recipe: &Value,
) -> Result<Vec<Value>, AppError> {
    let mut out = vec![];
    let prompt = input["prompt"].as_str().unwrap_or_default().to_owned();
    let mut spans = vec![];
    let mut edges = graph["edges"]
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .filter(|e| e["toNodeId"] == node["id"])
        .collect::<Vec<_>>();
    edges.sort_by_key(|e| e["order"].as_u64());
    for edge in edges {
        let id = text(&edge["fromNodeId"]);
        let key = text(&edge["toPort"]);
        let source = graph["nodes"]
            .as_array()
            .ok_or_else(bad)?
            .iter()
            .find(|n| n["id"] == id)
            .ok_or_else(bad)?;
        let token = format!("@[node:{id}]");
        let mut label = String::new();
        if key != "prompt" {
            let index = edge["order"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n < 500)
                .ok_or_else(bad)?;
            let list = input[key].as_array_mut().ok_or_else(bad)?;
            if list.len() <= index {
                list.resize(index + 1, json!({}));
            }
            out.push(json!({"NodeID":id,"Field":key,"Index":index}));
            let kind = match key {
                "referenceImages" => "图片",
                "referenceVideos" => "视频",
                "referenceAudios" => "音频",
                _ => return Err(bad()),
            };
            label = format!("@{kind}{}", index + 1);
        }
        if prompt.contains(&token) {
            for (index, _) in prompt.match_indices(&token) {
                spans.push((index, index + token.len()));
                out.push(json!({"NodeID":id,"Field":if key=="prompt"{"prompt"}else{"promptMention"},"Index":index,"Original":token,"ReferenceLabel":label}));
            }
        } else if key == "prompt" {
            let anchor = recipe["Bindings"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|b| {
                    b["Field"] == "prompt"
                        && b["NodeID"] == id
                        && prompt.contains(text(&b["Original"]))
                })
                .map(|v| text(&v["Original"]))
                .unwrap_or_else(|| text(&source["text"]));
            let (index, original) = if anchor.is_empty() {
                (0, prompt.as_str())
            } else {
                let mut found = prompt.match_indices(anchor);
                let (idx, matched) = found
                    .next()
                    .ok_or_else(|| AppError::bad_request("来源提示词找不到对应的文本输入"))?;
                if found.next().is_some() {
                    return Err(AppError::bad_request(
                        "来源文本在提示词中多次出现，请按节点引用",
                    ));
                }
                (idx, matched)
            };
            spans.push((index, index + original.len()));
            out.push(json!({"NodeID":id,"Field":"prompt","Index":index,"Original":original}));
        }
    }
    spans.sort_unstable();
    if spans
        .windows(2)
        .any(|pair| pair[0].1 > pair[1].0 || pair[0] == pair[1])
    {
        return Err(AppError::bad_request("文本输入片段重叠"));
    }
    for (field, _) in PORTS {
        let list = input[field].as_array_mut().ok_or_else(bad)?;
        let mut kept = Vec::new();
        for (index, item) in std::mem::take(list).into_iter().enumerate() {
            let bound = out
                .iter_mut()
                .find(|b| b["Field"] == field && b["Index"] == index);
            if let Some(b) = bound {
                b["Index"] = json!(kept.len());
            } else if resource(&item).is_err()
                || recipe["Bindings"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|b| b["Field"] == field && b["Index"] == index))
            {
                continue;
            }
            kept.push(item);
        }
        *list = kept;
    }
    Ok(out)
}

pub(crate) async fn compile(
    s: &AppState,
    d: &mut Value,
    team: bool,
    prior: &str,
    cipher: &str,
) -> Result<Snapshot, ApiError> {
    let mut compiler = Compiler {
        state: s,
        choices: Choices::load(s, team).await?,
        references: BTreeSet::new(),
        previous: decode(s, cipher)?,
        prior: if prior.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(prior).map_err(|_| bad())?
        },
        graph: d.clone(),
    };
    let mut all = json!({});
    for node in d["nodes"].as_array_mut().into_iter().flatten() {
        let kind = text(&node["mediaType"]).to_string();
        let op = text(&node["operationId"]);
        let option = text(&node["config"]["modelOption"]);
        if op == "image.describe" && compiler.choices.find("text", option, true).is_none() {
            return Err(AppError::bad_request("请选择当前可用且支持识图的文本模型").into());
        }
        if op.ends_with(".ai-upscale") && !compiler.choices.official {
            return Err(AppError::bad_request("请先连接个人官方算力").into());
        }
        if !op.starts_with("generate.") {
            continue;
        }
        if team {
            if compiler.choices.find(&kind, option, false).is_none() {
                return Err(AppError::bad_request("请选择当前团队已计价且可用的模型").into());
            }
        } else if let Some(recipe) = compiler.freeze(node, &kind).await? {
            all[text(&node["id"])] = recipe;
        }
    }
    if !team {
        prepare_images(s, d).await?;
    }
    for id in &compiler.references {
        if repo::get_resource(s.db.pool(), &s.workspace_id, id)
            .await?
            .is_none_or(|r| r.status != "ready")
        {
            return Err(AppError::not_found("工作流包含无权访问或已移除的参考素材").into());
        }
    }
    let cipher = if all == json!({}) {
        String::new()
    } else {
        crypto::encrypt(s.db.data_dir(), &all.to_string()).map_err(AppError::internal)?
    };
    Ok(Snapshot {
        definition: d.to_string(),
        cipher,
        references: compiler.references,
    })
}

pub(crate) async fn materialize(
    s: &AppState,
    run: &str,
    node: &Value,
    values: &HashMap<String, Value>,
) -> Result<Option<(Value, String)>, String> {
    let failure = || "当前工作流的原始配方不可用，未重新生成".to_owned();
    let cipher = workflow_recipes::run(s.db.pool(), &s.workspace_id, run)
        .await
        .map_err(|_| failure())?;
    let all = decode(s, &cipher).map_err(|_| failure())?;
    let Some(recipe) = all.get(text(&node["id"])) else {
        if !text(&node["sourceTaskId"]).is_empty() {
            return Err(failure());
        }
        return Ok(None);
    };
    let mut input = recipe["Request"]["input"].clone();
    let kind = text(&node["mediaType"]);
    let catalog = Choices::load(s, false).await.map_err(|_| failure())?;
    let option = text(&node["config"]["modelOption"]);
    let (chosen, edited) = selection(&catalog, kind, recipe, option).map_err(|_| failure())?;
    if edited || input["mode"] != kind || input["config"]["interfaceType"] != chosen["protocol"] {
        return Err(failure());
    }
    let mut prompt = input["prompt"].as_str().ok_or_else(failure)?.to_owned();
    let mut bindings = recipe["Bindings"].as_array().cloned().unwrap_or_default();
    bindings.sort_by_key(|b| std::cmp::Reverse(b["Index"].as_u64().unwrap_or_default()));
    for b in bindings {
        let source = text(&b["NodeID"]);
        let value = values.get(source).ok_or_else(failure)?;
        let index = b["Index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(failure)?;
        let key = text(&b["Field"]);
        if matches!(key, "prompt" | "promptMention") {
            let original = b["Original"].as_str().ok_or_else(failure)?;
            let end = index.checked_add(original.len()).ok_or_else(failure)?;
            if prompt.get(index..end) != Some(original) {
                return Err(failure());
            }
            let replacement = if key == "prompt" {
                text(&value["text"])
            } else {
                text(&b["ReferenceLabel"])
            };
            if replacement.is_empty() {
                return Err(failure());
            }
            prompt.replace_range(index..end, replacement);
        } else {
            let (_, media) = PORTS
                .into_iter()
                .find(|(field, _)| *field == key)
                .ok_or_else(failure)?;
            let target = input[key]
                .as_array_mut()
                .and_then(|a| a.get_mut(index))
                .ok_or_else(failure)?;
            let mut replacement = owned(s, value, media, &mut BTreeSet::new())
                .await
                .map_err(|_| failure())?;
            for name in ["id", "role"] {
                if let Some(v) = target.get(name) {
                    replacement[name] = v.clone();
                }
            }
            if recipe["VideoDurationSourceNodeID"] == source {
                let ms = replacement["durationMs"]
                    .as_i64()
                    .filter(|&v| v > 0)
                    .ok_or_else(failure)?;
                let seconds = ms / 1000 + i64::from(ms % 1000 != 0);
                input["config"]["videoSeconds"] = if input["config"]["videoSeconds"].is_string() {
                    json!(seconds.to_string())
                } else {
                    json!(seconds)
                };
            }
            input[key][index] = replacement;
        }
    }
    input["prompt"] = json!(prompt);
    if prompt.len() > 1 << 20 {
        return Err(failure());
    }
    for (port, k) in PORTS {
        for item in input[port].as_array().into_iter().flatten() {
            owned(s, item, k, &mut BTreeSet::new())
                .await
                .map_err(|_| failure())?;
        }
    }
    if !input["mask"].is_null() {
        owned(s, &input["mask"], "image", &mut BTreeSet::new())
            .await
            .map_err(|_| failure())?;
    }
    Ok(Some((
        input,
        text(&recipe["Request"]["operation"]).to_string(),
    )))
}
