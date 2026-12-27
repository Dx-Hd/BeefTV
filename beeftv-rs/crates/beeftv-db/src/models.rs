//! 1:1 对应原 Go `backend/internal/model` 的 SQLite 物理表模型与 JSON 序列化契约。
//!
//! 命名规则：
//! - SQLite 表名与列名严格对齐 Go GORM 物理表（如 `projects.name`、`canvas_snapshots.canvas_id`、`model_channels`、`dxtv_*`）
//! - JSON 字段遵循原后端 camelCase

use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRow {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRow {
    pub id: String,
    pub user_id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub project_type: String,
    pub aspect_ratio: String,
    pub source_type: String,
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub folder_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub cover_resource_id: String,
    pub style_preset_id: String,
    pub style_profile_json: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub default_image_model: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub default_video_model: String,
    pub status: String,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUnitRow {
    pub id: String,
    pub project_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub parent_id: String,
    pub kind: String,
    pub title: String,
    pub source_text: String,
    pub word_count: i64,
    pub status: String,
    pub position: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct CanvasProjectRow {
    pub id: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub project_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub library_folder_id: String,
    pub title: String,
    pub payload_json: String,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AssetRow {
    pub id: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub folder_id: String,
    pub kind: String,
    pub category: String,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub primary_version_id: String,
    pub title: String,
    pub payload_json: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ResourceRow {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub status: String,
    pub provider: String,
    pub endpoint: String,
    pub bucket: String,
    #[serde(skip_serializing)]
    pub storage_setting_id: String,
    pub object_key: String,
    pub public_url: String,
    pub mime_type: String,
    pub size: i64,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
    pub etag: String,
    pub playback_status: String,
    pub playback_object_key: String,
    pub playback_error: String,
    pub error: String,
    pub created_at: String,
    pub updated_at: String,
}

/// 供应商渠道配置视图模型（物理存储于 Go 兼容表 `model_channels`）。
/// `api_key_encrypted` / `secret_key_encrypted` 绝不序列化到外部 JSON。
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSettingRow {
    pub id: String,
    pub user_id: String,
    pub provider: String,
    pub name: String,
    pub base_url: String,
    #[serde(skip_serializing)]
    pub api_key_encrypted: String,
    #[serde(skip_serializing)]
    pub secret_key_encrypted: String,
    pub default_model: String,
    pub extra_json: String,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// 任务结局读投影（由后端统一计算，前端只读 `task.outcome`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskOutcome {
    pub phase: String,
    pub regenerate: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskRecovery {
    PollProvider,
    Deliver,
    Bind,
}

impl TaskRecovery {
    pub fn error_code(self) -> &'static str {
        match self {
            Self::PollProvider => "PROVIDER_POLL_PENDING",
            Self::Deliver => "DELIVERY_PENDING",
            Self::Bind => "BINDING_PENDING",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TaskRow {
    pub id: String,
    pub user_id: String,
    #[serde(default,skip_serializing_if="crate::correlation::hidden")]
    pub request_id: String,
    #[serde(default,skip_serializing_if="crate::correlation::hidden")]
    pub trace_id: String,
    pub project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_operation_id: Option<String>,
    #[serde(skip)]
    pub client_operation_hash: String,
    #[serde(rename = "type")]
    pub task_type: String,
    pub status: String,
    pub stage: String,
    pub progress: i64,
    pub prompt: String,
    pub operation: String,
    pub provider: String,
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub provider_request_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider_cancel_status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider_cancel_error: String,
    #[serde(default)]
    pub provider_cancel_attempts: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_cancel_requested_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_cancelled_at: Option<String>,
    pub input_json: String,
    pub result_json: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub text_draft: String,
    pub error: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub error_code: String,
    pub attempts: i64,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TaskOutcome>,
}

impl TaskRow {
    pub fn manual_replay(input_json: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(input_json)
            .ok()
            .is_some_and(|input| Self::is_replay(&input))
    }

    pub(crate) fn is_replay(input: &serde_json::Value) -> bool {
        input["replay"] == true
            || input["replay"].as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("true"))
    }

    pub fn with_outcome(mut self) -> Self {
        self.outcome = Some(self.disposition().0);
        self
    }

    // 只用可核实的状态、回执及产物判断。不能根据错误文案重发一次可能已扣费的请求。
    pub fn disposition(&self) -> (TaskOutcome, Option<TaskRecovery>) {
        let outcome = |phase: &str, regenerate: &str, reason: &str| TaskOutcome {
            phase: phase.into(),
            regenerate: regenerate.into(),
            reason: reason.into(),
        };
        let failed = |regenerate, reason| (outcome("failed", regenerate, reason), None);
        let pending = |reason, action| (outcome("retrievable", "blocked", reason), action);
        let code = self.error_code.trim().to_ascii_uppercase();
        let has_receipt = !self.provider_request_id.trim().is_empty();
        if self.status == "cancelled" {
            if Self::manual_replay(&self.input_json) {
                return failed("blocked", "replay_closed");
            }
            match self.provider_cancel_status.as_str() {
                "requested" => return failed("blocked", "cancellation_pending"),
                "confirmed" => return failed("confirm", "no_result"),
                "uncertain" if !has_receipt => return pending("evidence_unavailable", None),
                _ => {}
            }
        }
        if matches!(self.status.as_str(), "queued" | "running" | "text_replay" | "held") {
            return if matches!(code.as_str(), "DELIVERY_PENDING" | "BINDING_PENDING")
                || matches!(
                    self.stage.as_str(),
                    "materializing" | "downloading" | "fetching" | "delivering"
                ) {
                (outcome("fetching", "blocked", "result_fetching"), None)
            } else {
                (outcome("running", "blocked", "task_running"), None)
            };
        }
        let result: serde_json::Value = if self.result_json.trim().is_empty() {
            serde_json::Value::Null
        } else {
            match serde_json::from_str(&self.result_json) {
                Ok(value) => value,
                Err(_) => return pending("evidence_unavailable", None),
            }
        };
        let has_output = result["segments"].is_array() || result["outputs"].as_array().is_some_and(|a| !a.is_empty())
            || result["toolCalls"].as_array().is_some_and(|a| !a.is_empty())
            || ["text", "resourceId"]
                .iter()
                .any(|key| result[*key].as_str().is_some_and(|s| !s.is_empty()))
            || ["images", "video", "audio"]
                .iter()
                .any(|key| !result[*key].is_null());
        if self.status == "succeeded" {
            return match result["resultState"].as_str() {
                Some("FAILED_PERMANENT") => failed("confirm", "result_unrecoverable"),
                Some("PENDING_MATERIALIZATION" | "MATERIALIZING") => {
                    (outcome("fetching", "blocked", "result_fetching"), None)
                }
                Some("FAILED_RETRYABLE") => pending("delivery_pending", None),
                _ if has_output || !self.text_draft.is_empty() => {
                    (outcome("ready", "allowed", "result_ready"), None)
                }
                _ => pending("delivery_pending", None),
            };
        }
        if !matches!(self.status.as_str(), "failed" | "cancelled") {
            return pending("evidence_unavailable", None);
        }
        let image = matches!(self.task_type.as_str(),"canvas_image"|"team_image");
        let original = if image {
            "image_recovery_pending"
        } else {
            "provider_result_pending"
        };
        match code.as_str() {
            "BINDING_PENDING" if has_output => pending("delivery_pending", Some(TaskRecovery::Bind)),
            "DELIVERY_PENDING" if result["expectedOutputs"].as_u64().is_some_and(|n| n > 0) => {
                pending("delivery_pending", Some(TaskRecovery::Deliver))
            }
            "BINDING_PENDING" | "DELIVERY_PENDING" => pending("evidence_unavailable", None),
            "PROVIDER_POLL_PENDING"
            | "POLL_TIMEOUT"
            | "MEDIA_PROTOCOL_ERROR"
            | "INTERRUPTED"
            | "MATERIALIZATION_FAILED"
            | "SUBMISSION_UNKNOWN"
                if has_receipt =>
            {
                pending(original, Some(TaskRecovery::PollProvider))
            }
            "UNRECOVERABLE" => failed("confirm", "result_unrecoverable"),
            _ if has_output => pending("delivery_pending", None),
            "SETTLEMENT_PENDING" | "BILLING_PENDING" | "RECONCILE_PENDING" => {
                failed("blocked", "settlement_pending")
            }
            "CONTENT_POLICY_VIOLATION" | "CONTENT_MODERATION" => failed("confirm", "input_rejected"),
            _ if code.starts_with("SAFETY.INPUT.") => failed("confirm", "input_rejected"),
            "UPSTREAM_FAILED" | "NO_RESULT" => failed("confirm", "no_result"),
            "SUBMISSION_UNKNOWN" | "SUBMISSION_UNCERTAIN" | "PROVIDER_POLL_PENDING" => {
                pending("evidence_unavailable", None)
            }
            _ if self.stage == "submission_unknown" => pending("evidence_unavailable", None),
            _ if has_receipt => pending(original, Some(TaskRecovery::PollProvider)),
            "PROVIDER_NOT_CONFIGURED"
            | "MODEL_NOT_CONFIGURED"
            | "PLUGIN_NOT_FOUND"
            | "CONFIG_INVALID"
            | "KEY_DECRYPT_FAILED"
            | "INVALID_REQUEST"
            | "REQUEST_NOT_SENT" => failed("allowed", "request_not_sent"),
            _ if self.stage == "request_not_sent"
                || (self.status == "cancelled" && self.attempts == 0) =>
            {
                failed("allowed", "request_not_sent")
            }
            _ => failed("confirm", "task_failed"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TaskTextDeltaRow {
    pub id: String,
    pub user_id: String,
    pub task_id: String,
    pub sequence: i64,
    pub content: String,
    pub byte_count: i64,
    pub created_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TaskBindingRow {
    pub id: String,
    pub user_id: String,
    pub task_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub canvas_project_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub node_id: String,
    pub target_type: String,
    pub target_field: String,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub delivered_resource_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub delivered_asset_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub error: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct CanvasWorkflowRow {
    pub id: String,
    pub user_id: String,
    pub revision: i64,
    pub name: String,
    pub description: String,
    pub definition_json: String,
    #[serde(skip_serializing)]
    pub recipe_cipher: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct CanvasWorkflowRevisionRow {
    pub template_id: String,
    pub revision: i64,
    pub user_id: String,
    pub name: String,
    pub description: String,
    pub definition_json: String,
    #[serde(skip_serializing)]
    pub recipe_cipher: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct CanvasWorkflowRunRow {
    pub id: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_operation_id: Option<String>,
    pub template_id: String,
    pub template_revision: i64,
    pub template_name: String,
    pub definition_json: String,
    pub state_json: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct SkillRow {
    pub id: String,
    pub owner_id: String,
    pub author_name: String,
    pub name: String,
    pub description: String,
    pub instruction: String,
    pub version_label: String,
    pub source_type: String,
    pub status: i64,
    pub source: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TeamRow {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub credit_balance: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TeamUserRow {
    pub id: String,
    pub login: String,
    pub display_name: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub active: bool,
    pub login_failures: i64,
    #[serde(skip_serializing)]
    pub locked_until: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TeamMemberRow {
    pub id: String,
    pub team_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub user_id: String,
    pub login: String,
    pub display_name: String,
    pub role: String,
    pub active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TeamPointEventRow {
    pub id: String,
    pub team_id: String,
    pub operation_id: String,
    pub actor_id: String,
    pub member_id: String,
    pub kind: String,
    pub amount: i64,
    pub note: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ArtCritiqueRow {
    pub id: String,
    pub user_id: String,
    pub target_type: String,
    pub target_id: String,
    pub score: i64,
    pub summary: String,
    pub issues_json: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionRow {
    pub id: String,
    pub user_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub canvas_project_id: String,
    pub provider: String,
    pub model: String,
    pub status: String,
    pub max_budget_cents: i64,
    pub spent_budget_cents: i64,
    pub last_seq: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessageRow {
    pub id: String,
    pub session_id: String,
    pub seq: i64,
    pub role: String,
    pub content: String,
    pub cost_cents: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AgentProposalRow {
    pub id: String,
    pub user_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub canvas_project_id: String,
    pub action_type: String,
    pub summary: String,
    pub patch_json: String,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub result_json: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderRow {
    pub id: String,
    pub user_id: String,
    pub scope: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub parent_id: String,
    pub name: String,
    pub sort_order: i64,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub cover_resource_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct CanvasSnapshotRow {
    pub id: String,
    pub canvas_id: String,
    pub user_id: String,
    pub revision: i64,
    pub title: String,
    pub node_count: i64,
    pub connection_count: i64,
    pub payload_bytes: i64,
    pub payload_json: String,
    pub reason: String,
    pub content_updated_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProfileRow {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub provider: String,
    pub voice_key: String,
    pub language: String,
    pub timbre: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub sample_resource_id: String,
    pub compatible_models_json: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}
