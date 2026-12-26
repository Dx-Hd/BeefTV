use crate::{AppState, ApiError};
use beeftv_core::AppError;
use beeftv_db::repo;
use beeftv_media::ffmpeg::{resolve_ffmpeg, resolve_ffprobe};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

pub(crate) const MAX_DURATION_MS: i64 = 12 * 60 * 60 * 1000;

pub(crate) fn trim_range(config: &Value) -> Result<(i64, i64), AppError> {
    let milliseconds = |value: &Value| {
        value
            .as_f64()
            .filter(|v| (0.0..=MAX_DURATION_MS as f64 / 1000.0).contains(v))
            .map(|v| (v * 1000.0).round() as i64)
            .ok_or_else(|| AppError::bad_request("裁剪时间必须是有效的非负秒数"))
    };
    let start = config
        .get("startSeconds")
        .map(milliseconds)
        .transpose()?
        .unwrap_or(0);
    let end = milliseconds(&config["endSeconds"])?;
    if end <= start {
        return Err(AppError::bad_request("裁剪结束时间必须大于开始时间"));
    }
    Ok((start, end))
}

fn unavailable_reason(operation: &str) -> Option<&'static str> {
    match operation {
        "video.depth" => Some("云端未安装深度动作捕捉运行时和模型，请在支持该功能的桌面端执行"),
        "video.trim" | "video.merge" if resolve_ffmpeg().is_err() || resolve_ffprobe().is_err() => {
            Some("云端未安装 FFmpeg 或 FFprobe，暂时无法剪辑和合并视频")
        }
        _ => None,
    }
}

pub(super) fn core_operations() -> Vec<Value> {
    let generate_inputs = json!([
        { "id": "prompt", "label": "提示词", "mediaType": "text", "required": false, "multiple": true },
        { "id": "referenceImages", "label": "参考图片", "mediaType": "image", "required": false, "multiple": true },
        { "id": "referenceVideos", "label": "参考视频", "mediaType": "video", "required": false, "multiple": true },
        { "id": "referenceAudios", "label": "参考音频", "mediaType": "audio", "required": false, "multiple": true }
    ]);

    let mut ops = Vec::new();
    for (kind, name) in [
        ("image", "生成图片"),
        ("video", "生成视频"),
        ("audio", "生成音频"),
        ("text", "生成文本"),
    ] {
        let mut fields = vec![
            json!({ "key": "modelOption", "label": "模型", "type": "select" }),
            json!({ "key": "prompt", "label": "提示词", "type": "textarea" }),
            json!({ "key": "size", "label": "尺寸", "type": "string" }),
            json!({ "key": "quality", "label": "质量", "type": "string" }),
            json!({ "key": "videoSeconds", "label": "时长", "type": "number" }),
            json!({ "key": "seed", "label": "种子", "type": "number" }),
        ];
        if kind == "video" {
            fields.push(json!({ "key": "vquality", "label": "清晰度", "type": "select" }));
        }
        ops.push(json!({
            "id": format!("generate.{kind}"),
            "version": 1,
            "name": name,
            "outputType": kind,
            "inputs": generate_inputs,
            "fields": fields,
        }));
    }

    ops.push(json!({
        "id": "video.depth",
        "version": 1,
        "name": "深度动作捕捉",
        "outputType": "video",
        "inputs": [
            { "id": "video", "label": "视频", "mediaType": "video", "required": true, "multiple": false }
        ],
        "fields": [],
    }));
    ops.push(json!({
        "id": "video.trim",
        "version": 1,
        "name": "视频剪辑",
        "outputType": "video",
        "inputs": [
            { "id": "video", "label": "视频", "mediaType": "video", "required": true, "multiple": false }
        ],
        "fields": [
            { "key": "startSeconds", "label": "开始秒数", "type": "number" },
            { "key": "endSeconds", "label": "结束秒数", "type": "number" }
        ],
    }));
    ops.push(json!({
        "id": "video.merge",
        "version": 1,
        "name": "合并选中视频",
        "outputType": "video",
        "inputs": [
            { "id": "videos", "label": "视频片段", "mediaType": "video", "required": true, "multiple": true }
        ],
        "fields": [],
    }));

    for op in &mut ops {
        if let Some(reason) = unavailable_reason(op["id"].as_str().unwrap_or_default()) {
            op["unavailableReason"] = json!(reason);
        }
    }
    ops
}

fn default_definition() -> Value {
    json!({
        "version": 1,
        "nodes": [],
        "edges": [],
        "outputNodeIds": [],
    })
}

pub(super) fn validate_metadata(name: &str, description: &str) -> Result<String, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 || description.len() > 4000 {
        return Err(AppError::bad_request(
            "请输入 1–100 字的工作流名称，说明不超过 4000 字节",
        ));
    }
    Ok(trimmed.to_string())
}

pub(super) fn normalize_definition(raw: Value) -> Result<Value, AppError> {
    let mut obj = match raw {
        Value::Null => return Ok(default_definition()),
        Value::Object(map) => map,
        _ => return Err(AppError::bad_request("工作流定义必须是 JSON 对象")),
    };

    match obj.get("version") {
        None | Some(Value::Null) => {
            obj.insert("version".to_string(), json!(1));
        }
        Some(v) if v.as_i64() == Some(0) => {
            obj.insert("version".to_string(), json!(1));
        }
        Some(v) if v.as_i64() == Some(1) => {}
        Some(_) => {
            return Err(AppError::bad_request("工作流定义仅支持版本 1"));
        }
    }

    let nodes = match obj.remove("nodes") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(AppError::bad_request("工作流 nodes 必须是数组")),
    };
    if nodes.len() > 100 {
        return Err(AppError::bad_request("工作流节点数不能超过 100 个"));
    }

    let mut normalized_nodes = Vec::with_capacity(nodes.len());
    let mut node_ids = HashSet::with_capacity(nodes.len());
    for node in nodes {
        let mut node_obj = match node {
            Value::Object(map) => map,
            _ => return Err(AppError::bad_request("工作流节点必须是对象")),
        };
        let id = node_obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if id.is_empty() || id.len() > 128 {
            return Err(AppError::bad_request("工作流节点 ID 无效"));
        }
        if !node_ids.insert(id.to_string()) {
            return Err(AppError::bad_request(format!("节点 ID 重复：{id}")));
        }
        let media_type = node_obj.get("mediaType").and_then(Value::as_str).unwrap_or("");
        if !matches!(media_type, "image" | "video" | "audio" | "text") {
            return Err(AppError::bad_request(format!("节点 {id} 的素材类型不支持")));
        }
        let role = node_obj.get("role").and_then(Value::as_str).unwrap_or("");
        match role {
            "generation" => {
                let op_id = format!("generate.{media_type}");
                node_obj.insert("role".to_string(), json!("operation"));
                node_obj
                    .entry("operationId".to_string())
                    .or_insert_with(|| json!(op_id));
                node_obj
                    .entry("operationVersion".to_string())
                    .or_insert_with(|| json!(1));
            }
            "depth" => {
                node_obj.insert("role".to_string(), json!("operation"));
                node_obj
                    .entry("operationId".to_string())
                    .or_insert_with(|| json!("video.depth"));
                node_obj
                    .entry("operationVersion".to_string())
                    .or_insert_with(|| json!(1));
            }
            "input" | "constant" | "operation" => {}
            _ => {
                return Err(AppError::bad_request(format!("节点 {id} 的角色不支持")));
            }
        }
        if node_obj["role"] == "operation" {
            let operation = node_obj
                .get("operationId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(reason) = unavailable_reason(operation) {
                return Err(AppError::bad_request(reason));
            }
            if operation == "video.trim" {
                trim_range(node_obj.get("config").unwrap_or(&Value::Null))?;
            }
        }
        normalized_nodes.push(Value::Object(node_obj));
    }

    let edges = match obj.remove("edges") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(AppError::bad_request("工作流 edges 必须是数组")),
    };
    if edges.len() > 500 {
        return Err(AppError::bad_request("工作流连线数不能超过 500 条"));
    }

    let mut normalized_edges = Vec::with_capacity(edges.len());
    for edge in edges {
        let mut edge_obj = match edge {
            Value::Object(map) => map,
            _ => return Err(AppError::bad_request("工作流连线必须是对象")),
        };
        let from_id = edge_obj.get("fromNodeId").and_then(Value::as_str).unwrap_or("");
        let to_id = edge_obj.get("toNodeId").and_then(Value::as_str).unwrap_or("");
        if !node_ids.contains(from_id) || !node_ids.contains(to_id) || from_id == to_id {
            return Err(AppError::bad_request("工作流连线无效或引用了缺失节点"));
        }
        let has_from_port = edge_obj
            .get("fromPort")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_from_port {
            edge_obj.insert("fromPort".to_string(), json!("output"));
        }
        normalized_edges.push(Value::Object(edge_obj));
    }

    for node in &normalized_nodes {
        if node["role"] != "operation" {
            continue;
        }
        let port = match node["operationId"].as_str() {
            Some("video.merge") => "videos",
            Some("video.trim") => "video",
            _ => continue,
        };
        if node["mediaType"] != "video" {
            return Err(AppError::bad_request("剪辑和合并操作只能输出视频"));
        }
        let mut count = 0;
        for edge in normalized_edges
            .iter_mut()
            .filter(|e| e["toNodeId"] == node["id"])
        {
            if !normalized_nodes
                .iter()
                .any(|source| source["id"] == edge["fromNodeId"] && source["mediaType"] == "video")
                || edge.get("toPort").is_some_and(|value| value != port)
                || edge.get("order").is_some_and(|value| !value.is_u64())
            {
                return Err(AppError::bad_request("视频步骤的输入、端口或顺序无效"));
            }
            edge["toPort"] = json!(port);
            count += 1;
        }
        if port == "video" && count != 1 {
            return Err(AppError::bad_request("视频裁剪需要一个视频输入"));
        }
        if port == "videos" && count < 2 {
            return Err(AppError::bad_request("视频合并需要至少两个视频输入"));
        }
    }

    let output_node_ids = match obj.remove("outputNodeIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err(AppError::bad_request("工作流 outputNodeIds 必须是数组")),
    };
    let mut normalized_outputs = Vec::with_capacity(output_node_ids.len());
    let mut seen_outputs = HashSet::new();
    for item in output_node_ids {
        let id = item
            .as_str()
            .ok_or_else(|| AppError::bad_request("工作流 outputNodeIds 元素必须是字符串"))?;
        if !node_ids.contains(id) {
            return Err(AppError::bad_request(format!("工作流输出节点 {id} 不存在")));
        }
        if seen_outputs.insert(id.to_string()) {
            normalized_outputs.push(json!(id));
        }
    }

    obj.insert("nodes".to_string(), Value::Array(normalized_nodes));
    obj.insert("edges".to_string(), Value::Array(normalized_edges));
    obj.insert("outputNodeIds".to_string(), Value::Array(normalized_outputs));
    Ok(Value::Object(obj))
}

/// 素材类型由定义决定。请求只允许替换输入节点的值，不能把任意地址传入媒体进程。
pub(super) async fn input_values(
    state: &AppState,
    definition: &Value,
    overrides: Option<&Value>,
) -> Result<Value, ApiError> {
    let mut result = Map::new();
    for node in definition["nodes"].as_array().into_iter().flatten() {
        let id = node["id"].as_str().unwrap_or_default();
        let kind = node["mediaType"].as_str().unwrap_or_default();
        let value = match node["role"].as_str() {
            Some("input") => overrides.and_then(|values| values.get(id)).unwrap_or(node),
            Some("constant") => node,
            _ => continue,
        };
        let optional = overrides.is_none() && node["role"] == "input";
        if kind == "text" {
            let text = value["text"].as_str().unwrap_or_default();
            if (!optional && text.trim().is_empty()) || text.len() > 100_000 {
                return Err(AppError::bad_request(format!("请输入有效文本：{id}")).into());
            }
            result.insert(id.to_string(), json!({"text":text, "mediaType":kind}));
        } else {
            let resource_id = value["resourceId"].as_str().unwrap_or_default().trim();
            if optional && resource_id.is_empty() {
                continue;
            }
            if resource_id.is_empty() {
                return Err(AppError::bad_request(format!("请选择素材：{id}")).into());
            }
            let resource = repo::get_resource(state.db.pool(), &state.workspace_id, resource_id)
                .await?
                .ok_or_else(|| AppError::not_found(format!("找不到可用的素材：{id}")))?;
            if resource.status != "ready" || resource.kind != kind {
                return Err(AppError::bad_request(format!("素材未就绪或类型不匹配：{id}")).into());
            }
            result.insert(
                id.to_string(),
                json!({"resourceId": resource_id, "mediaType":kind}),
            );
        }
    }
    Ok(Value::Object(result))
}

pub(super) fn parse_stored_definition(definition_json: &str) -> Value {
    let parsed: Value = serde_json::from_str(definition_json).unwrap_or_else(|_| default_definition());
    let mut obj = match parsed {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if obj.get("version").and_then(Value::as_i64).unwrap_or(0) < 1 {
        obj.insert("version".to_string(), json!(1));
    }
    if !matches!(obj.get("nodes"), Some(Value::Array(_))) {
        obj.insert("nodes".to_string(), json!([]));
    }
    if !matches!(obj.get("edges"), Some(Value::Array(_))) {
        obj.insert("edges".to_string(), json!([]));
    }
    if !matches!(obj.get("outputNodeIds"), Some(Value::Array(_))) {
        obj.insert("outputNodeIds".to_string(), json!([]));
    }
    Value::Object(obj)
}
