//! 手动绑定和任务自动交付共用的节点结果字段与幂等标识。
use serde_json::{Map, Value, json};

#[derive(Debug, Default)]
pub struct ResolvedBindOutput {
    pub media_type: String,
    pub resource_id: String,
    pub storage_key: String,
    pub content: String,
    pub mime_type: String,
    pub bytes: i64,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
}

pub fn node_has_effect_key(metadata: &Map<String, Value>, effect_key: &str) -> bool {
    metadata
        .get("generationEffectKeys")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(effect_key)))
}

fn append_effect_key(metadata: &mut Map<String, Value>, effect_key: &str) {
    let trimmed = effect_key.trim();
    if trimmed.is_empty() {
        return;
    }
    let arr = metadata
        .entry("generationEffectKeys".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Value::Array(items) = arr {
        if !items.iter().any(|v| v.as_str() == Some(trimmed)) {
            items.push(json!(trimmed));
        }
    } else {
        *arr = json!([trimmed]);
    }
}

pub fn apply_generation_bind_metadata(
    metadata: &mut Map<String, Value>,
    task_id: &str,
    task_type: &str,
    resolved: &ResolvedBindOutput,
    effect_key: &str,
) {
    let replacing_video = resolved.media_type == "video"
        && ((!resolved.storage_key.is_empty()
            && metadata.get("storageKey").and_then(Value::as_str)
                != Some(resolved.storage_key.as_str()))
            || (!resolved.content.is_empty()
                && metadata.get("content").and_then(Value::as_str)
                    != Some(resolved.content.as_str())));
    if replacing_video {
        for key in [
            "previewContent",
            "videoPreview",
            "naturalWidth",
            "naturalHeight",
            "durationMs",
            "hasAudio",
            "bytes",
            "mimeType",
            "outputParameterWarning",
        ] {
            metadata.remove(key);
        }
    }

    if !resolved.content.is_empty() {
        metadata.insert("content".to_string(), json!(resolved.content));
    }
    if !resolved.storage_key.is_empty() {
        metadata.insert("storageKey".to_string(), json!(resolved.storage_key));
    }
    if !resolved.mime_type.is_empty() {
        metadata.insert("mimeType".to_string(), json!(resolved.mime_type));
    }
    if resolved.bytes > 0 {
        metadata.insert("bytes".to_string(), json!(resolved.bytes));
    }
    if resolved.width > 0 {
        metadata.insert("naturalWidth".to_string(), json!(resolved.width));
    }
    if resolved.height > 0 {
        metadata.insert("naturalHeight".to_string(), json!(resolved.height));
    }
    if resolved.duration_ms > 0 {
        metadata.insert("durationMs".to_string(), json!(resolved.duration_ms));
    }
    if resolved.media_type != "text" {
        metadata.insert("nodeRole".to_string(), json!("result"));
        metadata.insert("resultOrigin".to_string(), json!("generated"));
    }

    metadata.insert("status".to_string(), json!("success"));
    metadata.insert("taskId".to_string(), json!(task_id));
    if !task_type.trim().is_empty() {
        metadata.insert("taskType".to_string(), json!(task_type));
    }
    metadata.insert("taskStatus".to_string(), json!("succeeded"));
    metadata.insert("taskProgress".to_string(), json!(100));
    metadata.insert(
        "taskOutcome".to_string(),
        json!({
            "phase": "ready",
            "regenerate": "allowed",
            "reason": "result_ready",
        }),
    );

    for stale_key in [
        "taskStage",
        "taskErrorCode",
        "taskFailureDiagnostics",
        "taskOutcomeSource",
        "generationFailure",
        "generationPreflightError",
        "errorDetails",
        "generationErrorCode",
        "generationErrorSummary",
        "generationProviderCode",
        "resourceReloadAvailable",
        "failedPromptFingerprint",
        "failedInputFingerprint",
    ] {
        metadata.remove(stale_key);
    }

    append_effect_key(metadata, effect_key);
}
