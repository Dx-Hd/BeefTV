//! 文本和标识符按白名单单向投影。随机盐仅在一次收集期间有效，既可串联证据，又不能跨包追踪。
use beeftv_core::password::sha256_hex;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) struct Mask(Uuid);
impl Mask {
    pub(super) fn new() -> Self {
        Self(Uuid::new_v4())
    }
    pub(super) fn id(&self, v: &str) -> String {
        if v.is_empty() {
            return String::new();
        }
        format!("ref_{}", &sha256_hex(&format!("{}:{}", self.0, v))[..20])
    }

    /// 输入来自只读 SQL 的固定投影，未知字段一律丢弃。
    pub(super) fn record(&self, raw: &Value) -> Value {
        let mut out = json!({});
        for key in [
            "id",
            "taskId",
            "assetId",
            "resourceId",
            "assetVersionId",
            "clientOperationId",
            "canvasId",
            "projectId",
            "turnId",
            "sessionId",
            "nodeId",
            "requestId",
            "traceId",
            "providerRequestId",
            "provider",
            "model",
            "launchId",
            "spanId",
            "assistantSessionId",
            "assistantTurnId",
            "nodeTaskId",
            "nodeClientOperationId",
        ] {
            if let Some(v) = raw[key].as_str().filter(|v| !v.is_empty()) {
                out[key] = json!(self.id(v));
            }
        }
        for key in [
            "createdAt",
            "startedAt",
            "updatedAt",
            "completedAt",
            "timestamp",
            "sampledAt",
            "oldestAt",
            "newestAt",
        ] {
            if let Some(date) = raw[key].as_str().and_then(timestamp) {
                out[key] = json!(date);
            }
        }
        for key in [
            "stage",
            "state",
            "status",
            "level",
            "operation",
            "type",
            "kind",
            "category",
            "targetType",
            "canvasStatus",
            "storage",
            "playbackStatus",
            "capability",
            "errorCode",
            "code",
            "reason",
            "fileStatus",
            "phase",
            "nodeType",
            "nodeStatus",
            "source",
        ] {
            if let Some(v) = raw[key].as_str().filter(|v| !v.is_empty()) {
                out[key] = if safe_token(v) {
                    json!(v)
                } else {
                    json!(self.id(v))
                };
            }
        }
        for key in [
            "attempts",
            "progress",
            "pollCount",
            "inputTokens",
            "outputTokens",
            "cachedTokens",
            "statusCode",
            "httpStatus",
            "durationMs",
            "fileSize",
            "recordedSize",
            "revisionBefore",
            "continuationInvalidated",
            "width",
            "height",
            "errorCode",
            "readyState",
            "networkState",
            "revision",
            "outputIndex",
            "sessionCount",
            "retainedCount",
            "exportedCount",
            "droppedCount",
            "expiredCount",
            "writeErrorCount",
            "readErrorCount",
            "maxAgeHours",
            "maxEvents",
            "maxBytes",
        ] {
            if let Some(n) = raw[key].as_i64() {
                out[key] = json!(n.clamp(0, 1 << 50));
            }
        }
        for key in ["persisted", "nodePresent", "nodeHasMedia"] {
            if let Some(v) = raw[key].as_bool() {
                out[key] = json!(v);
            }
        }
        out
    }

    pub(super) fn event(&self, raw: &Value) -> Value {
        let mut out = self.record(raw);
        for name in ["media", "canvasBinding"] {
            if raw[name].is_object() {
                out[name] = self.record(&raw[name]);
            }
        }
        if let Some(v) = raw["message"].as_str().filter(|s| !s.is_empty()) {
            out["message"] = json!(reason(v));
            out["messageRef"] = json!(self.id(v));
        }
        out
    }
}

pub(super) fn timestamp(v: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v)
        .or_else(|_| DateTime::parse_from_str(v, "%Y-%m-%d %H:%M:%S%.f%:z"))
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| NaiveDateTime::parse_from_str(v, "%Y-%m-%d %H:%M:%S%.f").map(|d| d.and_utc()))
        .ok()
}

fn safe_token(v: &str) -> bool {
    matches!(
        v,
        "queued"
            | "running"
            | "processing"
            | "streaming"
            | "submitted"
            | "submitting"
            | "submission_unknown"
            | "pending"
            | "generating"
            | "polling"
            | "finalizing"
            | "completed"
            | "succeeded"
            | "success"
            | "failed"
            | "cancelled"
            | "canceled"
            | "retry_delivery"
            | "text_replay"
            | "cancel_requested"
            | "cancel_confirmed"
            | "cancel_uncertain"
            | "delivered"
            | "image"
            | "video"
            | "audio"
            | "text"
            | "transcription"
            | "character_turnaround"
            | "image_upscale"
            | "video_upscale"
            | "image_generation"
            | "video_generation"
            | "audio_generation"
            | "text_generation"
            | "canvas_node"
            | "request"
            | "navigation"
            | "action"
            | "task"
            | "runtime"
            | "environment"
            | "plugin"
            | "available"
            | "unavailable"
            | "partial"
            | "info"
            | "warning"
            | "warn"
            | "error"
            | "debug"
            | "ready"
            | "none"
            | "active"
            | "waiting"
            | "claimed"
            | "recovery"
            | "remote"
            | "local"
            | "unknown"
            | "metadata_missing"
            | "not_checked"
            | "present"
            | "unreadable"
            | "invalid_key"
            | "not_regular"
            | "missing"
            | "client"
            | "server"
            | "load"
            | "playback"
            | "loadstart"
            | "loadedmetadata"
            | "loadeddata"
            | "canplay"
            | "stalled"
            | "PROVIDER_POLL_PENDING"
            | "POLL_TIMEOUT"
            | "SUBMISSION_UNKNOWN"
            | "INVALID_REQUEST"
            | "BINDING_PENDING"
            | "DELIVERY_PENDING"
            | "UPSTREAM_FAILED"
            | "UNRECOVERABLE"
            | "CONFIG_INVALID"
            | "PROVIDER_NOT_CONFIGURED"
            | "MODEL_NOT_CONFIGURED"
            | "PLUGIN_NOT_FOUND"
            | "KEY_DECRYPT_FAILED"
            | "provider_query_failed"
            | "provider_submission_unknown"
            | "provider_reference_invalid"
    )
}

pub(super) fn reason(v: &str) -> &'static str {
    let lower = v.to_ascii_lowercase();
    for (label, terms) in [
        (
            "timeout",
            &["timeout", "timed out", "超时", "deadline exceeded"][..],
        ),
        (
            "disk-full",
            &["no space left", "not enough space", "空间不足"],
        ),
        (
            "permission-denied",
            &["permission denied", "access is denied", "无权访问"],
        ),
        ("connection-reset", &["connection reset"]),
        ("connection-refused", &["connection refused"]),
        ("verification-failed", &["文件损坏", "verification failed"]),
        ("missing", &["not found", "不存在"]),
    ] {
        if terms.iter().any(|term| lower.contains(term)) {
            return label;
        }
    }
    "details-redacted"
}

pub(super) fn version(v: &str) -> Option<&str> {
    let mut parts = v.trim_start_matches('v').split('.');
    (v.len() <= 24
        && (0..3).all(|_| {
            parts.next().is_some_and(|s| {
                !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit())
            })
        })
        && parts.next().is_none())
    .then_some(v)
}

pub(super) fn runtime(client: &Value, mask: &Mask) -> Value {
    let version = client["appVersion"]
        .as_str()
        .and_then(version)
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    let mut out = json!({"appVersion":version,"backendVersion":env!("CARGO_PKG_VERSION"),"backend":"rust","capabilities":{}});
    if let Some(value) = client["buildCommit"].as_str().filter(|v| !v.is_empty()) {
        out["buildCommit"] = json!(mask.id(value));
    }
    for (key, allow) in [
        (
            "os",
            &["Windows", "Android", "iOS", "macOS", "Linux", "Darwin"][..],
        ),
        (
            "browser",
            &[
                "Edge", "Edg/", "Chrome", "Firefox", "Safari", "WebKit", "WebView",
            ],
        ),
    ] {
        if let Some(name) = client[key]
            .as_str()
            .and_then(|v| allow.iter().find(|s| v.contains(**s)))
        {
            out[key] = json!(name);
        }
    }
    for flag in [
        "secureRandom",
        "randomUUID",
        "structuredClone",
        "indexedDB",
        "storageWritable",
        "storageTimedOut",
        "webGL",
        "h264",
        "hevc",
    ] {
        if let Some(v) = client["capabilities"][flag].as_bool() {
            out["capabilities"][flag] = json!(v);
        }
    }
    out
}
