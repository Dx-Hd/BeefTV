//! AI 助手结构化工具定义与执行器：
//! - 只读工具（自动执行）：画布摘要、项目/资产/任务列表、任务状态、技能列表与指令正文
//! - 写操作工具（强制转为待审批提案）：新增/修改/删除画布节点、发起生成任务

use beeftv_ops::WorkspaceOps;
use serde_json::{json, Value};
use uuid::Uuid;

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "get_canvas_summary",
                "description": "读取指定画布的标题、版本号和节点摘要（只读）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "canvasId": { "type": "string", "description": "画布 ID，留空则读取当前绑定画布" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_projects",
                "description": "列出当前工作区的项目（只读）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "返回数量上限，默认 20" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_assets",
                "description": "列出当前工作区的资产卡片（只读）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "返回数量上限，默认 20" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_tasks",
                "description": "列出当前工作区最近的生成任务与状态（只读）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "返回数量上限，默认 20" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "get_task_status",
                "description": "读取指定生成任务的详细状态与 outcome 结论（只读）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "taskId": { "type": "string" }
                    },
                    "required": ["taskId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_skills",
                "description": "列出当前工作区可用技能的 ID、名称和简介（只读）",
                "parameters": { "type": "object", "properties": {} }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "get_skill_instruction",
                "description": "读取指定技能的完整 instruction 规则正文（只读）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "skillId": { "type": "string" },
                        "name": { "type": "string" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "propose_canvas_node_create",
                "description": "提议向画布新增节点（需人工审批后生效）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "canvasId": { "type": "string" },
                        "nodeType": { "type": "string", "description": "如 storyboard / image / video / text" },
                        "label": { "type": "string" },
                        "prompt": { "type": "string" }
                    },
                    "required": ["label", "prompt"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "propose_canvas_node_update",
                "description": "提议修改画布已有节点（需人工审批后生效）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "canvasId": { "type": "string" },
                        "nodeId": { "type": "string" },
                        "patch": { "type": "object" }
                    },
                    "required": ["nodeId", "patch"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "propose_canvas_node_delete",
                "description": "提议删除画布节点（需人工审批后生效）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "canvasId": { "type": "string" },
                        "nodeId": { "type": "string" }
                    },
                    "required": ["nodeId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "propose_generation_task",
                "description": "提议发起一条文本/图片/视频/音频生成任务（需人工审批后入队执行）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "projectId": { "type": "string" },
                        "taskType": { "type": "string", "description": "text / image / video / audio" },
                        "provider": { "type": "string" },
                        "model": { "type": "string" },
                        "prompt": { "type": "string" },
                        "input": { "type": "object" }
                    },
                    "required": ["taskType", "prompt"]
                }
            }
        }),
    ]
}

pub fn public_tool_catalog() -> Vec<Value> {
    tool_definitions()
        .into_iter()
        .filter_map(|def| {
            let f = def.get("function")?;
            let name = f.get("name")?.as_str()?;
            let access = if name.starts_with("propose_") {
                "proposal_required"
            } else {
                "read_only"
            };
            Some(json!({
                "name": name,
                "description": f.get("description").cloned().unwrap_or(json!("")),
                "access": access,
                "parameters": f.get("parameters").cloned().unwrap_or(json!({}))
            }))
        })
        .collect()
}

pub fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "propose_canvas_node_create"
            | "propose_canvas_node_update"
            | "propose_canvas_node_delete"
            | "propose_generation_task"
    )
}

pub async fn execute_read_tool(
    ops: &WorkspaceOps,
    name: &str,
    args: &Value,
    default_canvas_id: &str,
) -> Result<Value, String> {
    match name {
        "get_canvas_summary" => {
            let canvas_id = args
                .get("canvasId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_canvas_id);
            if canvas_id.is_empty() {
                return Err("当前会话未绑定画布，请先提供 canvasId".to_string());
            }
            let summary = ops
                .get_canvas_summary(canvas_id)
                .await
                .map_err(|e| e.message)?;
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "list_projects" => {
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20).clamp(1, 50);
            let items = ops.list_projects(limit).await.map_err(|e| e.message)?;
            serde_json::to_value(items).map_err(|e| e.to_string())
        }
        "list_assets" => {
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20).clamp(1, 50);
            let items = ops.list_assets(limit).await.map_err(|e| e.message)?;
            serde_json::to_value(items).map_err(|e| e.to_string())
        }
        "list_tasks" => {
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20).clamp(1, 50);
            let items = ops.list_tasks(limit).await.map_err(|e| e.message)?;
            serde_json::to_value(items).map_err(|e| e.to_string())
        }
        "get_task_status" => {
            let task_id = args
                .get("taskId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 taskId".to_string())?;
            let task = ops.get_task(task_id).await.map_err(|e| e.message)?;
            serde_json::to_value(task).map_err(|e| e.to_string())
        }
        "list_skills" => {
            let skills = ops.list_skills().await.map_err(|e| e.message)?;
            let brief: Vec<Value> = skills
                .into_iter()
                .map(|s| {
                    json!({
                        "id": s.id,
                        "name": s.name,
                        "version": s.version_label,
                        "description": s.description,
                        "enabled": s.status == 1
                    })
                })
                .collect();
            Ok(json!({ "skills": brief }))
        }
        "get_skill_instruction" => {
            let target_id = args.get("skillId").and_then(Value::as_str).unwrap_or("").trim();
            let target_name = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let skills = ops.list_skills().await.map_err(|e| e.message)?;
            let found = skills.into_iter().find(|s| {
                (!target_id.is_empty() && s.id == target_id)
                    || (!target_name.is_empty() && s.name.eq_ignore_ascii_case(target_name))
            });
            match found {
                Some(s) => Ok(json!({
                    "id": s.id,
                    "name": s.name,
                    "version": s.version_label,
                    "instruction": s.instruction
                })),
                None => Err("未找到指定技能".to_string()),
            }
        }
        other => Err(format!("不支持的只读工具: {other}")),
    }
}

/// 将写操作工具调用转换为待人工审批提案 `(action_type, canvas_id, summary, patch)`。
pub fn build_mutation_proposal(
    name: &str,
    args: &Value,
    default_canvas_id: &str,
) -> Result<(String, String, String, Value), String> {
    let resolved_canvas = args
        .get("canvasId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_canvas_id)
        .to_string();

    match name {
        "propose_canvas_node_create" => {
            if resolved_canvas.is_empty() {
                return Err("新增节点提案缺少 canvasId".to_string());
            }
            let node_id = format!("agent-node-{}", &Uuid::new_v4().to_string()[..8]);
            let node_type = args
                .get("nodeType")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("storyboard");
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("新节点");
            let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("");
            let patch = json!({
                "id": node_id,
                "type": node_type,
                "data": {
                    "label": label,
                    "prompt": prompt,
                    "createdBy": "beeftv-agent"
                }
            });
            Ok((
                "add_node".to_string(),
                resolved_canvas,
                format!("向画布新增节点「{label}」({node_id})"),
                patch,
            ))
        }
        "propose_canvas_node_update" => {
            if resolved_canvas.is_empty() {
                return Err("修改节点提案缺少 canvasId".to_string());
            }
            let node_id = args
                .get("nodeId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 nodeId".to_string())?;
            let patch = args
                .get("patch")
                .cloned()
                .filter(Value::is_object)
                .ok_or_else(|| "缺少 patch 对象".to_string())?;
            Ok((
                "update_node".to_string(),
                resolved_canvas,
                format!("修改画布节点 {node_id}"),
                json!({ "nodeId": node_id, "patch": patch }),
            ))
        }
        "propose_canvas_node_delete" => {
            if resolved_canvas.is_empty() {
                return Err("删除节点提案缺少 canvasId".to_string());
            }
            let node_id = args
                .get("nodeId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 nodeId".to_string())?;
            Ok((
                "delete_node".to_string(),
                resolved_canvas,
                format!("删除画布节点 {node_id}"),
                json!({ "nodeId": node_id }),
            ))
        }
        "propose_generation_task" => {
            let task_type = args
                .get("taskType")
                .and_then(Value::as_str)
                .unwrap_or("text")
                .trim();
            let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("");
            if prompt.trim().is_empty() {
                return Err("生成任务 prompt 不能为空".to_string());
            }
            let patch = json!({
                "projectId": args.get("projectId").and_then(Value::as_str).unwrap_or(""),
                "type": task_type,
                "provider": args.get("provider").and_then(Value::as_str).unwrap_or("mock"),
                "model": args.get("model").and_then(Value::as_str).unwrap_or(""),
                "prompt": prompt,
                "input": args.get("input").cloned().unwrap_or_else(|| json!({}))
            });
            Ok((
                "create_task".to_string(),
                resolved_canvas,
                format!("创建 {task_type} 生成任务：{}", prompt.chars().take(24).collect::<String>()),
                patch,
            ))
        }
        other => Err(format!("不支持的写操作提案工具: {other}")),
    }
}
