use super::*;
use beeftv_db::repo_managed_media::Settlement;

pub(super) enum Status {
    Waiting,
    Unclear,
    Ready,
    Failed,
}

pub(super) fn matches(v: &Value, reference: &str, kind: &str, model: &str) -> bool {
    v["task_ref"] == reference
        && v["media_type"] == kind
        && v.get("model").is_none_or(|v| v == model)
}
fn mark(v: &Value, key: &str) -> Run<Option<String>> {
    if v[key].is_null() {
        return Ok(None);
    }
    let value = field(v, key);
    if value.len() > 48
        || value.is_empty()
        || !value.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        return Err(pending());
    }
    Ok(Some(value.to_owned()))
}

pub(super) async fn record(
    db: &Database,
    t: &TaskRow,
    reference: &str,
    v: &mut Value,
    kind: &str,
    model: &str,
) -> Run<()> {
    if !matches(v, reference, kind, model) {
        return Err(pending());
    }
    let job = field(v, "task_id");
    if !job.is_empty() && !valid_id(job) {
        return Err(pending());
    }
    let deadline = match &v["reconcile_deadline"] {
        Value::Null => None,
        value => {
            let date = value
                .as_i64()
                .and_then(|n| chrono::DateTime::<chrono::Utc>::from_timestamp(n, 0))
                .or_else(|| {
                    chrono::DateTime::parse_from_rfc3339(value.as_str()?)
                        .ok()
                        .map(|d| d.to_utc())
                })
                .ok_or_else(pending)?;
            Some(date.to_rfc3339())
        }
    };
    let incoming = Settlement {
        billing: mark(v, "billing_state")?,
        usage: mark(v, "usage_state")?,
        deadline,
        job: (!job.is_empty()).then(|| job.to_owned()),
    };
    let saved = journal::record(db.pool(), t, reference, &incoming)
        .await
        .map_err(|_| pending())?;
    // 轮询可以只返回变化字段，不能把缺失的结算字段当作原预扣已经完成。
    for (name, state) in [
        ("billing_state", saved.billing),
        ("usage_state", saved.usage),
    ] {
        if let Some(value) = state.filter(|v| !v.is_empty()) {
            v[name] = json!(value);
        }
    }
    if let Some(deadline) = saved
        .deadline
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        v["reconcile_deadline"] = json!(deadline.timestamp());
    }
    Ok(())
}

pub(super) fn classify(v: &Value) -> Status {
    let billing = field(v, "billing_state");
    let usage = field(v, "usage_state");
    if matches!(
        field(&v["error"], "code"),
        "media_delivery_pending" | "media_result_unknown"
    ) {
        return Status::Unclear;
    }
    match field(v, "status") {
        "queued" | "running" | "processing" | "in_progress" | "pending" | "submitted" => {
            Status::Waiting
        }
        "completed"
            if matches!(
                billing,
                "" | "charged" | "completed" | "settled" | "free" | "not_charged"
            ) && !matches!(usage, "pending" | "reserved" | "unknown" | "failed") =>
        {
            Status::Ready
        }
        "failed" | "cancelled" | "canceled"
            if matches!(billing, "" | "not_charged" | "refunded" | "free")
                && !matches!(usage, "pending" | "reserved" | "unknown") =>
        {
            Status::Failed
        }
        _ => Status::Unclear,
    }
}

pub(super) fn failed(v: &Value) -> TaskRunError {
    let reason = field(&v["error"], "reason");
    let message = match reason {
        "insufficient_quota" | "insufficient_user_quota" => "官方媒体余额不足，未完成生成",
        "invalid_input" | "invalid_reference" => "官方媒体服务拒绝当前输入，请检查参考素材",
        _ => "官方媒体服务确认生成失败或已取消",
    };
    TaskRunError::failed("UPSTREAM_FAILED", message)
}

fn layer(meta: &Value) -> Value {
    let mut clean = json!({});
    for key in [
        "layer_index",
        "index",
        "width",
        "height",
        "opacity",
        "x",
        "y",
        "z",
        "duration_ms",
        "durationMs",
    ] {
        if meta[key].is_number() {
            clean[key] = meta[key].clone();
        }
    }
    if let Some(label) = meta["name"].as_str().filter(|v| {
        v.len() <= 80
            && v.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
    }) {
        clean["name"] = json!(label);
    }
    for key in ["x", "y", "width", "height"] {
        if meta["bounds"][key].is_number() {
            clean["bounds"][key] = meta["bounds"][key].clone();
        }
    }
    clean
}

pub(super) fn deliver(c: &Client<'_>, reference: &str, kind: &str, v: &Value) -> Run<TaskOutcome> {
    let rows = v["outputs"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 128 && (kind == "image" || a.len() == 1))
        .ok_or_else(pending)?;
    let mut outputs = vec![];
    let mut layers = vec![];
    let mut meta = json!({});
    let mut has_layer = false;
    for (index, item) in rows.iter().enumerate() {
        if item["kind"] != kind {
            return Err(pending());
        }
        let url = c.link(field(item, "url")).map_err(|_| pending())?;
        let mut info = layer(&item["metadata"]);
        has_layer |= info != json!({});
        info["imageIndex"] = json!(index);
        layers.push(info);
        outputs.push(MediaOutput {
            url: url.to_string(),
            kind: kind.into(),
            b64_json: String::new(),
            mime_type: String::new(),
            width: 0,
            height: 0,
            duration_ms: 0,
        });
    }
    if has_layer && kind == "image" {
        meta["imageLayers"] = Value::Array(layers);
    }
    if let Some(global) = v["metadata"]["layers"]
        .as_array()
        .filter(|a| a.len() <= 128)
    {
        meta["metadata"]["layers"] = Value::Array(global.iter().map(layer).collect());
    }
    if v["metadata"]["created"].is_number() {
        meta["metadata"]["created"] = v["metadata"]["created"].clone();
    }
    for key in [
        "input_tokens",
        "output_tokens",
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
    ] {
        if v["usage"][key].is_u64() {
            meta["usage"][key] = v["usage"][key].clone();
        }
    }
    for (key, to) in [
        ("quota", "quota"),
        ("reserved_quota", "reservedQuota"),
        ("charged_quota", "chargedQuota"),
        ("adjustment_quota", "adjustmentQuota"),
        ("reconcile_deadline", "reconcileDeadline"),
    ] {
        if v[key].is_i64() {
            meta[to] = v[key].clone();
        }
    }
    for (key, to) in [
        ("billing_state", "billingState"),
        ("usage_state", "usageState"),
    ] {
        if let Some(value) = mark(v, key)? {
            meta[to] = json!(value);
        }
    }
    Ok(TaskOutcome::Managed(
        MediaGenerationResult {
            binary: None,
            direct: false,
            provider_request_id: reference.into(),
            outputs,
        },
        meta,
    ))
}
