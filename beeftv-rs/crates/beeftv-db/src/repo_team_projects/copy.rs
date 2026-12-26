//! 复制时保留内容及静态工作流定义，清除执行状态，为聊天与消息分配独立身份。
use super::{ProjectError, Result, drawings::clear_runtime};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const INVALID: ProjectError = ProjectError::Conflict("画布引用不完整，请刷新后再复制");
fn present(v: &Value) -> bool {
    !v.is_null() && v != false && v != "" && v != 0
}
fn id(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty()).ok_or(INVALID)
}

fn sanitize(meta: &mut Value) -> Result<()> {
    if present(&meta["videoDraftTaskId"])
        || meta["videoEditOperation"] == "draft_to_final"
        || present(&meta["fileUpload"])
        || meta["mediaConversion"]["status"] == "processing"
    {
        return Err(ProjectError::Conflict(
            "画布包含未完成的上传或生成引用，请先处理后重试",
        ));
    }
    let pending = [
        "taskId",
        "taskClientOperationId",
        "generationSubmissionState",
        "agentGenerationContinuation",
    ]
    .iter()
    .any(|k| present(&meta[*k]));
    let reset = meta["status"] == "loading" || pending && meta["status"] == "error";
    if reset {
        meta["status"] = json!(
            if present(&meta["content"]) || present(&meta["storageKey"]) {
                "success"
            } else {
                "idle"
            }
        );
    }
    meta.as_object_mut().ok_or(INVALID)?.retain(|key, _| {
        !key.to_ascii_lowercase().starts_with("task")
            && !matches!(
                key.as_str(),
                "generationSubmissionState"
                    | "generationFailure"
                    | "generationEffectKeys"
                    | "generationBatches"
                    | "upscaleBatch"
                    | "retryOf"
                    | "retryOutcome"
                    | "retryInputHash"
                    | "attemptGroupId"
                    | "agentGenerationContinuation"
                    | "sessionId"
                    | "processingLabel"
                    | "failedPromptFingerprint"
                    | "failedInputFingerprint"
                    | "lastGenerationRequestFingerprint"
                    | "generationPreflightError"
            )
            && !(reset
                && matches!(
                    key.as_str(),
                    "errorDetails"
                        | "generationErrorCode"
                        | "generationErrorSummary"
                        | "generationProviderCode"
                ))
    });
    if let Some(workflow) = meta
        .get_mut("reusableWorkflow")
        .and_then(Value::as_object_mut)
    {
        for field in ["run", "intent", "error", "runApplied"] {
            workflow.remove(field);
        }
    }
    if let Some(slot) = meta.get_mut("workflowSlot").and_then(Value::as_object_mut) {
        slot.remove("status");
        slot.remove("error");
    }
    Ok(())
}

fn sessions(doc: &mut Value) -> Result<()> {
    let mut sessions = HashMap::new();
    if doc["chatSessions"].is_null() {
        doc["chatSessions"] = json!([]);
    }
    for session in doc["chatSessions"].as_array_mut().ok_or(INVALID)? {
        let old = id(&session["id"])?.to_owned();
        let fresh = format!("team-chat-{}", Uuid::new_v4());
        if sessions.insert(old, fresh.clone()).is_some() {
            return Err(INVALID);
        }
        session["id"] = json!(fresh);
        session
            .as_object_mut()
            .ok_or(INVALID)?
            .remove("generationEffectKeys");
        for message in session["messages"].as_array_mut().ok_or(INVALID)? {
            if !message.is_object() {
                return Err(INVALID);
            }
            message["id"] = json!(format!("team-message-{}", Uuid::new_v4()));
        }
    }
    doc["activeChatId"] = match doc["activeChatId"].as_str() {
        Some(active) if !active.is_empty() => json!(sessions.get(active).ok_or(INVALID)?),
        _ => Value::Null,
    };
    Ok(())
}

pub(super) fn prepare(doc: &mut Value) -> Result<()> {
    let mut ids = HashSet::new();
    let mut workflow_ops = Vec::new();
    for (n, node) in doc["nodes"]
        .as_array_mut()
        .ok_or(INVALID)?
        .iter_mut()
        .enumerate()
    {
        if !ids.insert(id(&node["id"])?.to_owned()) {
            return Err(INVALID);
        }
        let drawing = id(&node["type"])? == "drawing";
        let meta = &mut node["metadata"];
        if meta.is_null() {
            continue;
        }
        if !drawing && present(&meta["drawingId"]) {
            return Err(INVALID);
        }
        sanitize(meta)?;
        if let Some(steps) = meta["reusableWorkflow"]["definition"]["nodes"].as_array() {
            for (idx, step) in steps.iter().enumerate() {
                if let Some(op) = step["operationId"].as_str() {
                    workflow_ops.push((n, idx, op.to_owned()));
                }
            }
        }
    }
    let mut links = HashSet::new();
    for edge in doc["connections"].as_array().ok_or(INVALID)? {
        if !links.insert(id(&edge["id"])?)
            || !ids.contains(id(&edge["fromNodeId"])?)
            || !ids.contains(id(&edge["toNodeId"])?)
        {
            return Err(INVALID);
        }
    }
    sessions(doc)?;
    clear_runtime(doc);
    // 工作流定义的 operationId 是静态算子，不是正在执行的任务编号。
    for (node, idx, op) in workflow_ops {
        doc["nodes"][node]["metadata"]["reusableWorkflow"]["definition"]["nodes"][idx]["operationId"] =
            json!(op);
    }
    Ok(())
}
