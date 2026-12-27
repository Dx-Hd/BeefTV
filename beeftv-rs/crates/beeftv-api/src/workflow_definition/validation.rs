use super::*;

fn invalid() -> AppError {
    AppError::bad_request("工作流操作、端口或版本不匹配")
}

pub(crate) fn crop(
    config: &Value,
    width: u32,
    height: u32,
    video: bool,
) -> Result<(u32, u32, u32, u32), AppError> {
    let coords = |offset: &str, size: &str, total: u32| -> Result<(u32, u32), AppError> {
        let start = config
            .get(offset)
            .map_or(Some(0.), Value::as_f64)
            .ok_or_else(invalid)?;
        let extent = config[size].as_f64().ok_or_else(invalid)?;
        if start < 0. || extent <= 0. || start + extent > 1.000001 {
            return Err(AppError::bad_request("裁切区域必须在 0 到 1 的画面比例内"));
        }
        let start = (start * f64::from(total)) as u32;
        let extent = extent * f64::from(total);
        let (offset, length) = if video {
            (start / 2 * 2, extent as u32 / 2 * 2)
        } else {
            (start, extent.ceil() as u32)
        };
        if length == 0 {
            return Err(AppError::bad_request("裁切区域过小"));
        }
        let length = length.min(total);
        Ok((offset.min(total - length), length))
    };
    let (x, w) = coords("x", "width", width)?;
    let (y, h) = coords("y", "height", height)?;
    Ok((x, y, w, h))
}

fn config(node: &Value, op: &Value) -> Result<(), AppError> {
    let cfg = &node["config"];
    if !cfg.is_null() {
        for (key, value) in cfg.as_object().ok_or_else(invalid)? {
            let field = op["fields"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["key"] == *key)
                .ok_or_else(|| AppError::bad_request("工作流包含不支持的操作参数"))?;
            let ok = if field["type"] == "number" {
                value.is_number()
                    || op["id"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("generate."))
                        && value.as_str().is_some_and(|s| {
                            s.is_empty() || s.parse::<f64>().is_ok_and(f64::is_finite)
                        })
            } else {
                value.is_string()
            };
            if !ok {
                return Err(AppError::bad_request("工作流操作参数类型无效"));
            }
        }
    }
    match op["id"].as_str().unwrap_or_default() {
        "video.trim" => {
            trim_range(cfg)?;
        }
        "image.crop" | "video.crop" => {
            crop(cfg, 1_000_000, 1_000_000, false)?;
        }
        "image.resize" => {
            if cfg["longEdge"]
                .as_f64()
                .is_none_or(|n| !(16.0..=4096.0).contains(&n) || n.fract() != 0.0)
                || cfg
                    .get("algorithm")
                    .is_some_and(|a| !matches!(a.as_str(), Some("high" | "bilinear" | "nearest")))
            {
                return Err(AppError::bad_request(
                    "请选择 16 至 4096 的整数长边及有效插值算法",
                ));
            }
        }
        "video.frame"
            if cfg
                .get("seconds")
                .is_some_and(|v| v.as_f64().is_none_or(|n| !(0.0..=43200.).contains(&n))) =>
        {
            return Err(AppError::bad_request("截帧时间无效"));
        }
        "image.ai-upscale" | "video.ai-upscale" => {
            crate::routes_media_upscale::validate_workflow(node)?
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn graph(nodes: &[Value], edges: &mut [Value], team: bool) -> Result<(), AppError> {
    let operations = core_operations(team);
    for node in nodes {
        let source = node["sourceTaskId"].as_str().unwrap_or_default();
        if !source.is_empty()
            && (team
                || !node["operationId"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("generate.")))
        {
            return Err(AppError::bad_request("此步骤不能引用个人原任务配方"));
        }
        if node
            .get("sourceTaskId")
            .is_some_and(|v| !v.is_null() && (!v.is_string() || source.trim() != source))
        {
            return Err(invalid());
        }
        let inbound = edges.iter_mut().filter(|e| e["toNodeId"] == node["id"]);
        if node["role"] != "operation" {
            if inbound.count() != 0
                || node["operationId"].as_str().is_some_and(|s| !s.is_empty())
                || node["operationVersion"].as_i64().is_some_and(|v| v != 0)
            {
                return Err(invalid());
            }
            continue;
        }
        let op = operations
            .iter()
            .find(|o| o["id"] == node["operationId"])
            .ok_or_else(invalid)?;
        if node["operationVersion"] != op["version"] || node["mediaType"] != op["outputType"] {
            return Err(invalid());
        }
        if let Some(reason) = op["unavailableReason"].as_str() {
            return Err(AppError::bad_request(reason));
        }
        config(node, op)?;
        let ports = op["inputs"].as_array().unwrap();
        let mut slots = HashSet::new();
        for edge in inbound {
            let from = nodes
                .iter()
                .find(|n| n["id"] == edge["fromNodeId"])
                .ok_or_else(invalid)?;
            let port = ports
                .iter()
                .find(|p| p["mediaType"] == from["mediaType"])
                .ok_or_else(invalid)?;
            let name = port["id"].as_str().unwrap();
            if edge["fromPort"] != "output"
                || edge.get("toPort").is_some_and(|v| v != "" && v != name)
                || (port["multiple"] != true && slots.iter().any(|(key, _)| *key == name))
            {
                return Err(invalid());
            }
            let order = match edge.get("order") {
                Some(value) => value.as_u64().ok_or_else(invalid)?,
                None => slots.iter().filter(|(key, _)| *key == name).count() as u64,
            };
            if !slots.insert((name, order)) {
                return Err(AppError::bad_request("工作流端口的输入顺序重复"));
            }
            edge["toPort"] = json!(name);
            edge["order"] = json!(order);
        }
        if ports.iter().any(|p| p["required"] == true) && slots.is_empty()
            || op["id"] == "video.merge" && slots.len() < 2
        {
            return Err(AppError::bad_request("工作流处理步骤缺少必要的输入"));
        }
        let duration = node["videoDurationSourceNodeId"]
            .as_str()
            .unwrap_or_default();
        if !duration.is_empty()
            && (op["id"] != "generate.video"
                || !edges.iter().any(|e| {
                    e["toNodeId"] == node["id"]
                        && e["toPort"] == "referenceVideos"
                        && e["fromNodeId"] == duration
                }))
        {
            return Err(AppError::bad_request("指定的时长来源不是该步骤的参考视频"));
        }
    }
    Ok(())
}
