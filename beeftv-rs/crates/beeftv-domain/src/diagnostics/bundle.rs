use super::{
    Runtime, environment, files,
    redaction::{self, Mask},
};
use beeftv_core::AppError;
use beeftv_db::{
    Database, DbError,
    repo_diagnostics::{self, Scope, Source},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use uuid::Uuid;

pub const SCHEMA_VERSION: u8 = 3;
const MAX_EVENTS: usize = 500;
const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportRequest {
    from: String,
    to: String,
    task_id: String,
    project_id: String,
    description: String,
    runtime: Value,
    client_events: Vec<Value>,
    client_coverage: Value,
}

pub struct Bundle {
    pub id: String,
    pub filename: String,
    pub preview: Value,
    pub files: BTreeMap<String, Vec<u8>>,
}

struct Window {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
}
impl Window {
    fn parse(input: &ExportRequest, now: DateTime<Utc>) -> Result<Self, AppError> {
        let parse = |s: &str, fallback| {
            if s.trim().is_empty() {
                Ok(fallback)
            } else {
                DateTime::parse_from_rfc3339(s.trim())
                    .map(|v| v.with_timezone(&Utc))
                    .map_err(|_| AppError::bad_request("诊断时间格式无效"))
            }
        };
        let from = parse(&input.from, now - chrono::Duration::minutes(30))?;
        let to = parse(&input.to, now)?.min(now);
        if to <= from {
            return Err(AppError::bad_request("诊断时间范围无效"));
        }
        if to - from > chrono::Duration::hours(24) {
            return Err(AppError::bad_request("诊断时间范围不能超过 24 小时"));
        }
        Ok(Self { from, to })
    }
    fn matches(&self, event: &Value, scope: &Scope) -> bool {
        if let Some(v) = event["timestamp"].as_str().filter(|v| !v.is_empty()) {
            let Ok(at) = DateTime::parse_from_rfc3339(v) else {
                return false;
            };
            if at < self.from || at > self.to {
                return false;
            }
        } else if !scope.task.is_empty() || !scope.project.is_empty() {
            return false;
        }
        if !scope.task.is_empty() {
            return event["taskId"] == scope.task;
        }
        scope.project.is_empty()
            || event["canvasId"] == scope.project
            || event["projectId"] == scope.project
    }
}

pub async fn collect(
    db: &Database,
    user: &str,
    runtime: &Runtime,
    input: ExportRequest,
) -> Result<Bundle, AppError> {
    let now = Utc::now();
    let window = Window::parse(&input, now)?;
    let mut scope = Scope {
        task: input.task_id.trim().into(),
        project: input.project_id.trim().into(),
        from: window.from.to_rfc3339(),
        to: window.to.to_rfc3339(),
    };
    let snapshot = repo_diagnostics::read(db.pool(), user, &scope)
        .await
        .map_err(|e| match e {
            DbError::Invalid(msg) => AppError::bad_request(msg),
            _ => AppError::new(500, "无法核对诊断范围，请检查工作区数据库。"),
        })?;
    scope.project = snapshot.project;
    let path = db.data_dir().to_owned();
    let checks = environment(db, runtime, false).await;
    tokio::task::spawn_blocking(move || {
        let mut report = Report::new(scope, window, now);
        report.client(&input);
        report.server(snapshot.sources, &path);
        report.finish(&path, input, checks)
    })
    .await
    .map_err(|_| AppError::new(500, "无法收集诊断信息"))
}

struct Report {
    scope: Scope,
    window: Window,
    now: DateTime<Utc>,
    mask: Mask,
    files: BTreeMap<String, Vec<u8>>,
    counts: Value,
    collectors: Value,
    findings: Vec<Value>,
    remaining: usize,
    truncated: bool,
}

impl Report {
    fn new(scope: Scope, window: Window, now: DateTime<Utc>) -> Self {
        Self {
            scope,
            window,
            now,
            mask: Mask::new(),
            files: BTreeMap::new(),
            counts: json!({}),
            collectors: json!({}),
            findings: Vec::new(),
            remaining: MAX_RECORD_BYTES,
            truncated: false,
        }
    }

    fn json(&mut self, name: &str, body: &Value) {
        self.files
            .insert(name.into(), body.to_string().into_bytes());
    }

    fn coverage(&mut self, name: &str, status: &str, count: usize, scope: &str, reason: &str) {
        let mut doc = json!({"status":status,"scope":scope,"records":count,"from":self.window.from,"to":self.window.to});
        if !reason.is_empty() {
            doc["reason"] = json!(reason);
        }
        if status == "truncated" {
            self.truncated = true;
        }
        self.collectors[name] = doc;
    }

    // 优先保留最新条目，ZIP 内恢复时间正序。只在完整行之间截断。
    fn records(&mut self, source: Source, omitted: usize, reason: &str) {
        let mut chunks = Vec::new();
        for record in source.rows.iter().rev() {
            let mut chunk = record.to_string().into_bytes();
            chunk.push(b'\n');
            if chunk.len() > self.remaining {
                break;
            }
            self.remaining -= chunk.len();
            chunks.push(chunk);
        }
        let count = chunks.len();
        let skipped = source.rows.len() - count;
        let (status, reason) = if skipped > 0 {
            ("truncated", "byte_budget")
        } else {
            (source.status, reason)
        };
        self.coverage(source.key, status, count, source.scope, reason);
        let info = &mut self.collectors[source.key];
        info["limit"] = json!(source.limit);
        if omitted + skipped > 0 {
            info["omittedAtLeast"] = json!(omitted + skipped);
        }
        let key = if source.key == "assistantRuntime" {
            "assistantEvidence"
        } else {
            source.key
        };
        self.counts[key] = json!(count);
        let path = if key == "clientEvents" {
            "client/events.jsonl".into()
        } else {
            format!("backend/{}.jsonl", source.file)
        };
        chunks.reverse();
        self.files.insert(path, chunks.concat());
    }

    fn client(&mut self, input: &ExportRequest) {
        let excess = input.client_events.len().saturating_sub(MAX_EVENTS);
        let events = input
            .client_events
            .iter()
            .skip(excess)
            .filter(|e| e.is_object() && self.window.matches(e, &self.scope))
            .map(|e| self.mask.event(e))
            .collect();
        let mut history = self.mask.record(&input.client_coverage);
        let number = |key: &str| history[key].as_u64().unwrap_or_default() as usize;
        let lost = number("droppedCount").saturating_add(number("expiredCount"));
        let (status, reason) = if excess > 0 {
            ("truncated", "record_limit")
        } else if lost > 0 {
            ("truncated", "client_retention")
        } else if input.client_coverage.is_null() {
            ("partial", "client_coverage_missing")
        } else if input.client_coverage["status"] == "unavailable" {
            ("unavailable", "client_storage_unavailable")
        } else if number("readErrorCount") > 0 || number("writeErrorCount") > 0 {
            ("partial", "client_storage_errors")
        } else if history["persisted"] != true {
            ("partial", "memory_only")
        } else if history["status"] != "available" {
            ("partial", "client_collection_partial")
        } else {
            ("complete", "")
        };
        self.records(
            Source {
                key: "clientEvents",
                file: "events",
                scope: "client_retained_history",
                limit: MAX_EVENTS,
                status,
                rows: events,
            },
            excess.saturating_add(lost),
            reason,
        );
        history["exportedCount"] = self.counts["clientEvents"].clone();
        history["status"] = json!(status);
        self.json("context/client-coverage.json", &history);
    }

    fn server(&mut self, sources: Vec<Source>, root: &Path) {
        let mut events = vec![];
        let mut trace_status = "unavailable";
        for mut source in sources {
            let mut reason = match source.status {
                "unavailable" => "collector_not_supported",
                "failed" => "collection_failed",
                "partial" => "record_invalid",
                "truncated" => "record_limit",
                _ => "",
            };
            let omitted = usize::from(source.status == "truncated");
            for record in &mut source.rows {
                if source.key == "resources"
                    && !files::resource(root, record, self.now)
                    && source.status == "complete"
                {
                    source.status = "partial";
                    reason = "file_inspection_unavailable";
                }
                if source.key == "canvasBindings"
                    && record["canvasStatus"] == "unavailable"
                    && source.status == "complete"
                {
                    source.status = "partial";
                    reason = "canvas_snapshot_unavailable";
                }
                *record = self.mask.record(record);
                self.observe(source.key, record);
            }
            // Rust 的事务日志保留状态切换，不能据此推断未采集的服务端请求轨迹。
            if source.key == "taskLogs" {
                trace_status = match source.status {
                    "failed" => "failed",
                    "truncated" => "truncated",
                    _ => "partial",
                };
                for log in &source.rows {
                    if log["stage"].is_string()
                        && log["createdAt"]
                            .as_str()
                            .and_then(redaction::timestamp)
                            .is_some_and(|at| at >= self.window.from && at <= self.window.to)
                    {
                        events.push(json!({"id":log["id"],"taskId":log["taskId"],"timestamp":log["createdAt"],
                            "status":log["level"],"name":"task.stage","phase":log["stage"]}));
                    }
                }
            }
            self.records(source, omitted, reason);
        }
        self.records(
            Source {
                key: "backendEvents",
                file: "events",
                scope: "task_state_transitions",
                limit: 2000,
                status: trace_status,
                rows: events,
            },
            usize::from(trace_status == "truncated"),
            "task_log_events_only",
        );
        let coverage = self.collectors["backendEvents"].clone();
        self.json("backend/event-coverage.json", &coverage);
    }

    fn observe(&mut self, stage: &str, row: &Value) {
        let (reason, detail) = if stage == "tasks" && row["status"] == "failed" {
            ("task_failed", "任务记录显示执行失败。")
        } else if stage == "resources"
            && matches!(
                row["fileStatus"].as_str(),
                Some("missing" | "metadata_missing" | "invalid_key" | "not_regular")
            )
        {
            ("resource_unavailable", "交付物的文件或资源记录不可用。")
        } else if stage == "resources"
            && row["fileStatus"] == "present"
            && row["recordedSize"].is_number()
            && row["recordedSize"] != row["fileSize"]
        {
            ("resource_size_mismatch", "资源文件大小与记录不一致。")
        } else if stage == "upstreamCalls" && row["statusCode"].as_i64().is_some_and(|s| s >= 400) {
            ("upstream_error", "上游返回错误状态码。")
        } else if stage == "canvasBindings" && row["canvasStatus"] == "unavailable" {
            ("canvas_unavailable", "任务绑定的画布当前不可用。")
        } else {
            return;
        };
        self.findings.push(json!({"id":format!("finding_{}",self.findings.len()+1),"stage":stage,"status":"confirmed",
            "reason":reason,"explanation":detail,"evidenceRefs":[row["id"]]}));
    }

    fn finish(mut self, root: &Path, input: ExportRequest, checks: Value) -> Bundle {
        let updates = files::updates(root, self.window.from, self.window.to);
        let (status, reason) = match updates.status {
            "missing" => ("unavailable", "no_update_log"),
            "unreadable" => ("failed", "update_log_unreadable"),
            _ if updates.truncated => ("truncated", "byte_budget"),
            _ => ("complete", ""),
        };
        self.coverage("updateLog", status, updates.lines, "window", reason);
        let update_log = updates.metadata();
        self.json("desktop/update-log.json", &update_log);
        self.files
            .insert("desktop/update.log".into(), updates.text.into_bytes());
        match files::model_summary(root, &self.mask) {
            Ok(Some(summary)) => {
                let (status, reason) = if summary["truncated"] == true {
                    ("truncated", "record_limit")
                } else {
                    ("complete", "")
                };
                self.coverage("modelConfig", status, 1, "current_state", reason);
                self.json("context/model-config.json", &summary);
            }
            Ok(None) => self.coverage(
                "modelConfig",
                "unavailable",
                0,
                "current_state",
                "not_configured",
            ),
            Err(()) => self.coverage(
                "modelConfig",
                "failed",
                0,
                "current_state",
                "configuration_unreadable",
            ),
        }
        self.json("context/environment.json", &checks);
        self.coverage("environment", "complete", 1, "current_state", "");
        for check in checks["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["status"] == "error")
        {
            self.findings.push(json!({"id":format!("finding_{}",self.findings.len()+1),"status":"confirmed",
                "stage":"environment","reason":check["id"],"explanation":check["detail"],"evidenceRefs":[check["id"]]}));
        }
        let findings = Value::Array(std::mem::take(&mut self.findings));
        self.json("findings.json", &findings);
        let mut runtime = redaction::runtime(&input.runtime, &self.mask);
        runtime["server"] = checks["runtime"].clone();
        self.json("context/runtime.json", &runtime);
        let id = format!(
            "DIAG_{}",
            Uuid::new_v4().simple().to_string()[..8].to_ascii_uppercase()
        );
        let mut manifest = json!({"schemaVersion":SCHEMA_VERSION,"redactionVersion":1,"bundleId":id,"generatedAt":self.now,
            "appVersion":runtime["appVersion"],"timeRange":{"from":self.window.from,"to":self.window.to},
            "truncated":self.truncated,"collectors":self.collectors,"counts":self.counts});
        for (name, val) in [
            ("taskId", &self.scope.task),
            ("projectId", &self.scope.project),
        ] {
            if !val.is_empty() {
                manifest[name] = json!(self.mask.id(val));
            }
        }
        if !input.description.trim().is_empty() {
            manifest["description"] = json!(redaction::reason(&input.description));
        }
        if runtime["buildCommit"].is_string() {
            manifest["buildCommit"] = runtime["buildCommit"].clone();
        }
        self.json("manifest.json", &manifest);
        self.files.insert("README.txt".into(),
            "BeefTV 诊断包。时间以 UTC 记录。标识符仅在本包内可关联。描述和消息只保留故障类别，未收集提示词、媒体、请求正文、密钥和本机路径。请先检查 manifest.json 中的采集范围和截断情况。".as_bytes().to_vec());
        let bytes = self.files.values().map(Vec::len).sum::<usize>() + self.files.len() * 160 + 22;
        let preview = json!({"clientEventLimit":MAX_EVENTS,"taskCount":self.counts["tasks"],
            "taskLogCount":self.counts["taskLogs"],"apiCallCount":self.counts["upstreamCalls"],
            "canvasBindingCount":self.counts["canvasBindings"],"assistantTurnCount":self.counts["assistantTurns"],
            "assistantEvidenceCount":self.counts["assistantEvidence"],"resourcesCount":self.counts["resources"],
            "backendEventCount":self.counts["backendEvents"],"estimatedBytes":bytes,"willTruncate":self.truncated,
            "collectors":self.collectors,"updateLog":update_log});
        let filename = format!(
            "beeftv-diagnostics-{}-{id}.zip",
            self.now.format("%Y%m%d-%H%M%S")
        );
        Bundle {
            id,
            filename,
            preview,
            files: self.files,
        }
    }
}
