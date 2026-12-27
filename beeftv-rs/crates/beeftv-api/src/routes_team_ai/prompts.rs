//! 从已保存团队画布重建提示词。摘要包含实际素材内容和版本，不接受浏览器发来的提示快照。
use super::{
    generation::{digest, id, invalid, skills, stale, string},
    valid_id,
};
use crate::AppState;
use beeftv_core::{AppError, Result};
use beeftv_db::{
    models::{CanvasProjectRow, TeamMemberRow},
    repo,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) struct Plan {
    pub model: String,
    pub prompt: String,
    pub context: String,
    pub rows: String,
    pub count: i64,
    pub duration: i64,
    pub skills: Vec<beeftv_db::repo_team_ai::SkillProof>,
}

pub(super) fn first<'a>(v: &'a Value, fields: &[&str]) -> &'a str {
    fields
        .iter()
        .map(|k| string(&v[*k]))
        .find(|v| !v.is_empty())
        .unwrap_or("")
}
pub(super) fn busy(meta: &Value) -> bool {
    meta["status"] == "loading"
        || matches!(string(&meta["taskStatus"]), "queued" | "running")
        || matches!(
            string(&meta["generationSubmissionState"]),
            "submitting" | "unknown"
        )
}

pub(super) async fn asset(s: &AppState, team: &str, key: &str) -> Result<Value> {
    if !valid_id(key, 80) {
        return Err(invalid());
    }
    let row = repo::get_asset(s.db.pool(), team, key)
        .await
        .map_err(AppError::internal)?
        .filter(|r| r.status != "archived")
        .ok_or_else(|| AppError::forbidden("仅可引用本团队有效素材"))?;
    let mut v: Value = serde_json::from_str(&row.payload_json).map_err(|_| invalid())?;
    if !v.is_object() || v["status"] == "archived" || v["id"] != key || v["kind"] != row.kind {
        return Err(stale());
    }
    v["versionProof"] = json!(digest(&json!([
        row.updated_at,
        row.primary_version_id,
        row.payload_json
    ])));
    Ok(v)
}

fn shot_option(v: &Value, duration: bool) -> Result<i64> {
    if v.is_null() || v == "auto" || v == "" {
        return Ok(0);
    }
    let n = v
        .as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .ok_or_else(invalid)?;
    if if duration {
        matches!(n, 5 | 10 | 15 | 30)
    } else {
        (1..=10).contains(&n)
    } {
        Ok(n)
    } else {
        Err(invalid())
    }
}

fn validate(meta: &Value, story: bool) -> Result<()> {
    if !meta.is_object()
        || busy(meta)
        || meta["workflowKind"] == "character"
        || [
            "providerOptions",
            "textOptions",
            "systemPrompt",
            "skillSnapshot",
            "agentRequests",
            "referenceImages",
            "referenceVideos",
            "referenceAudios",
            "promptTemplateOperation",
            "promptTemplateVariables",
            "styleExecutionPlan",
        ]
        .iter()
        .any(|k| !meta[*k].is_null())
        || ["skillIds", "skillVersions", "skillFiles", "references"]
            .iter()
            .any(|k| !meta[*k].is_null() && meta[*k].as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err(AppError::conflict(
            "当前节点正在处理或使用了不支持的生成参数",
        ));
    }
    if !story
        && (!first(
            meta,
            &["taskId", "taskClientOperationId", "storageKey", "content"],
        )
        .is_empty()
            || (!meta["textCount"].is_null() && meta["textCount"] != 1 && meta["textCount"] != "1"))
    {
        return Err(AppError::conflict("生成目标需为空闲的单个文本节点"));
    }
    Ok(())
}

async fn source(
    s: &AppState,
    m: &TeamMemberRow,
    row: &CanvasProjectRow,
    node: &Value,
    story: bool,
) -> Result<(&'static str, Value)> {
    let meta = &node["metadata"];
    if busy(meta) {
        return Err(stale());
    }
    let mut info = json!({"id":node["id"],"title":node["title"]});
    if meta["workflowKind"] == "character" {
        let key = id(&meta["characterAssetId"], 80)?;
        let version = id(&meta["characterVersionId"], 80)?;
        let actor = super::character(s, row, key, version).await?;
        info["character"] = actor;
        return Ok(("角色", info));
    }
    let kind = string(&node["type"]);
    let label = match kind {
        "text" => "文本",
        "image" if story => "图片",
        "video" if story => "视频",
        "audio" if story => "音频",
        "drawing" if story => "绘图",
        _ => return Err(invalid()),
    };
    if kind == "text" {
        let content = first(meta, &["content", "prompt"]);
        if content.is_empty() {
            return Err(invalid());
        }
        info["text"] = json!(content);
    } else {
        info["description"] = json!(first(meta, &["prompt", "workflowDescription"]));
    }
    let asset_id = string(&meta["assetId"]);
    if !string(&meta["teamGenerationAssetId"]).is_empty()
        && meta["teamGenerationAssetId"] != asset_id
    {
        return Err(stale());
    }
    if !asset_id.is_empty() {
        let item = asset(s, &m.team_id, asset_id).await?;
        if item["kind"] != kind || (kind == "text" && item["data"]["content"] != info["text"]) {
            return Err(stale());
        }
        info["proof"] = item["versionProof"].clone();
    } else if kind != "text" {
        let rid = string(&meta["storageKey"])
            .strip_prefix("resource:")
            .ok_or_else(stale)?;
        let resource = repo::get_resource(s.db.pool(), &m.team_id, rid)
            .await
            .map_err(AppError::internal)?
            .filter(|r| {
                r.status == "ready" && (r.kind == kind || kind == "drawing" && r.kind == "image")
            })
            .ok_or_else(stale)?;
        info["proof"] = json!(digest(&json!([
            resource.id,
            resource.etag,
            resource.updated_at
        ])));
    }
    Ok((label, info))
}

pub(super) async fn prepare(
    s: &AppState,
    m: &TeamMemberRow,
    row: &CanvasProjectRow,
    doc: &Value,
    target: &str,
    story_model: &str,
) -> Result<Plan> {
    let story = !story_model.is_empty();
    let nodes = doc["nodes"]
        .as_array()
        .filter(|v| v.len() <= 10000)
        .ok_or_else(invalid)?;
    let edges = doc["connections"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if edges.len() > 50000 {
        return Err(invalid());
    }
    let mut index = HashMap::new();
    for node in nodes {
        if index.insert(id(&node["id"], 80)?, node).is_some() {
            return Err(invalid());
        }
    }
    let node = index.get(target).ok_or_else(stale)?;
    if node["type"] != if story { "script" } else { "text" } {
        return Err(invalid());
    }
    let meta = &node["metadata"];
    validate(meta, story)?;
    let mut prompt = first(meta, &["composerContent", "prompt"]).to_owned();
    if prompt.is_empty() || prompt.len() > 256 * 1024 {
        return Err(AppError::bad_request("请填写有效的创作内容"));
    }
    let model = if story {
        if !string(&meta["model"]).is_empty() && meta["model"] != story_model {
            return Err(stale());
        }
        story_model
    } else {
        id(&meta["model"], 320)?
    };
    let mut receiver = target;
    if story
        && let Some(config) = edges.iter().find(|e| {
            e["fromNodeId"] == target
                && index
                    .get(string(&e["toNodeId"]))
                    .is_some_and(|n| n["type"] == "config")
        })
    {
        let config = string(&config["toNodeId"]);
        if edges
            .iter()
            .any(|e| e["toNodeId"] == config && e["fromNodeId"] != target)
        {
            receiver = config;
        }
    }
    let mut refs = vec![];
    let mut counts = HashMap::new();
    let mut connected = HashSet::new();
    for edge in edges.iter().filter(|e| e["toNodeId"] == receiver) {
        let key = string(&edge["fromNodeId"]);
        if story && key == target && receiver != target {
            continue;
        }
        if key == target || !connected.insert(key) || connected.len() > 60 {
            return Err(invalid());
        }
        let source_node = index.get(key).ok_or_else(invalid)?;
        if story && source_node["type"] == "config" {
            continue;
        }
        let (kind, mut entry) = source(s, m, row, source_node, story).await?;
        let count = counts.entry(kind).or_insert(0usize);
        *count += 1;
        let label = format!("{kind}{count}");
        prompt = prompt.replace(&format!("@[node:{key}]"), &format!("@{label}"));
        entry["label"] = json!(label);
        refs.push(entry);
    }
    let mut mentioned = HashSet::new();
    for token in prompt.clone().split("@[asset:").skip(1) {
        let (key, _) = token.split_once(']').ok_or_else(invalid)?;
        if !mentioned.insert(key.to_owned()) {
            continue;
        }
        if mentioned.len() > 60 {
            return Err(invalid());
        }
        let item = asset(s, &m.team_id, key).await?;
        if !story && item["kind"] != "text" {
            return Err(invalid());
        }
        let title = first(&item, &["name", "title", "id"]);
        let text = first(&item["data"], &["content", "description", "prompt"]);
        if item["kind"] == "text" && text.is_empty() {
            return Err(invalid());
        }
        refs.push(json!({"assetId":key,"title":title,"text":if item["kind"]=="text"{text}else{""},"kind":item["kind"],"proof":item["versionProof"]}));
        prompt = prompt.replace(&format!("@[asset:{key}]"), &format!("@{title}"));
    }
    if prompt.contains("@[node:") || prompt.contains("@[asset:") {
        return Err(invalid());
    }
    for token in prompt.split('@').skip(1) {
        for kind in ["文本", "图片", "视频", "音频", "角色", "绘图"] {
            if let Some(rest) = token.strip_prefix(kind) {
                let number: String = rest
                    .trim_start()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                if !number.is_empty()
                    && number
                        .parse::<usize>()
                        .ok()
                        .is_none_or(|n| n == 0 || n > *counts.get(kind).unwrap_or(&0))
                {
                    return Err(invalid());
                }
            }
        }
    }
    if !story && (prompt.contains("@[skill:") || prompt.contains("@技能")) {
        return Err(invalid());
    }
    let (mut prompt, skills) = if story {
        skills(s, m, &prompt).await?
    } else {
        (prompt, vec![])
    };
    if !refs.is_empty() {
        for item in &refs {
            prompt.push_str(&format!(
                "\n\n【{}】\n{}",
                first(item, &["label", "title"]),
                if item["text"].is_string() {
                    string(&item["text"]).to_owned()
                } else {
                    item.to_string()
                }
            ));
        }
    }
    let mut plan = Plan {
        model: model.to_owned(),
        prompt,
        context: String::new(),
        rows: String::new(),
        count: 0,
        duration: 0,
        skills,
    };
    if story {
        let style = nodes
            .iter()
            .find(|n| n["metadata"]["workflowKind"] == "styleboard")
            .map(|n| &n["metadata"])
            .ok_or_else(|| AppError::bad_request("请先设置项目画风"))?;
        let preset = id(&style["stylePresetId"], 160)?;
        let visual = first(style, &["content", "prompt"]);
        if visual.is_empty() {
            return Err(AppError::bad_request("请先填写项目画风"));
        }
        let profile = string(&style["styleProfileJson"]);
        if !profile.is_empty() && serde_json::from_str::<Value>(profile).is_err() {
            return Err(invalid());
        }
        plan.count = shot_option(&meta["storyboardShotCount"], false)?;
        plan.duration = shot_option(&meta["storyboardShotDuration"], true)?;
        let mut assets = vec![];
        for n in nodes {
            let data = &n["metadata"];
            if data["workflowKind"] == "character" && !string(&data["characterAssetId"]).is_empty()
            {
                let (_, item) = source(s, m, row, n, true).await?;
                assets.push(item);
            } else if matches!(string(&n["type"]), "image" | "drawing" | "video" | "audio")
                && !matches!(
                    string(&data["workflowKind"]),
                    "shot" | "action_board" | "final"
                )
                && !first(data, &["content", "storageKey", "assetId"]).is_empty()
                && assets.len() < 60
            {
                assets.push(json!({"id":n["id"],"title":n["title"],"type":n["type"],"description":first(data,&["prompt","workflowDescription"]),
                    "proof":digest(&json!([data["storageKey"],data["assetId"],data["content"]]))}));
            }
        }
        let count = if plan.count > 0 {
            format!("严格 {} 个镜头", plan.count)
        } else {
            "按剧情合理拆分，最多 100 个镜头".into()
        };
        let duration = if plan.duration > 0 {
            format!("每镜严格 {} 秒", plan.duration)
        } else {
            "每镜 1 至 60 秒".into()
        };
        plan.prompt = format!(
            "将原文拆成可拍摄分镜，保留原有情节和对白。{count}，{duration}。仅输出 JSON 对象，rows 为镜头数组，字段为 durationSeconds、plotDescription、dialogue、camera、motion、imageGenerationPrompt、videoMotionPrompt、characters（角色名数组）、assetBindings（仅使用下列素材 nodeId、role、priority）。\n项目画风 {preset}：{visual}\n{profile}\n可用素材：{}\n原文：\n{}",
            Value::Array(assets),
            plan.prompt
        );
        plan.context = digest(&json!([row.id, target, model, plan.prompt, refs]));
        if !plan.skills.is_empty() {
            plan.context = digest(&json!([plan.context,plan.skills]));
        }
        plan.rows = digest(&meta["storyboard"]["rows"]);
    } else if !refs.is_empty() {
        plan.context = digest(&json!([
            m.team_id,
            m.id,
            row.revision,
            target,
            plan.prompt,
            refs
        ]));
    }
    if plan.prompt.len() > 1024 * 1024 {
        return Err(AppError::bad_request("文本上下文超过上限"));
    }
    Ok(plan)
}
