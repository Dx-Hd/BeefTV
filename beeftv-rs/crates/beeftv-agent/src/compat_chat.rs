//! 前端 `/api/assistant/*` 兼容层能力：
//! - 按画布维度的会话列表、当前会话管理（`system_settings`）、激活与级联删除
//! - 历史消息聚合为 `AssistantTurn[]`
//! - 基于 `data_dir/model-config.json` 真实文本渠道的 NDJSON 流式对话与取消控制

use crate::AgentRuntime;
use crate::model_config::{AssistantModelStatus, resolve_text_model};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::models::{AgentMessageRow, AgentSessionRow};
use beeftv_db::repo;
use beeftv_providers::client::ProviderClientError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{RwLock, watch};
use uuid::Uuid;

const CURRENT_SESSION_PREFIX: &str = "assistant_current_session:";
const DEFAULT_SESSION_TITLE: &str = "新创作会话";

#[derive(Debug, Clone)]
pub(crate) struct ActiveChatHandle {
    pub id: Uuid,
    pub canvas_id: String,
    pub session_id: String,
    pub request_id: Option<String>,
    pub cancel_tx: watch::Sender<bool>,
}

pub struct ActiveChatGuard {
    handles: Arc<RwLock<Vec<ActiveChatHandle>>>,
    id: Uuid,
}

impl Drop for ActiveChatGuard {
    fn drop(&mut self) {
        let handles = Arc::clone(&self.handles);
        let id = self.id;
        tokio::spawn(async move {
            let mut guard = handles.write().await;
            guard.retain(|h| h.id != id);
        });
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasSessionSummary {
    pub session_id: String,
    pub title: String,
    pub updated_at: String,
    pub turn_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasSessionList {
    pub current_session_id: Option<String>,
    pub sessions: Vec<CanvasSessionSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResult {
    pub deleted: bool,
    pub session_id: String,
    pub current_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantTurnView {
    pub turn_id: String,
    pub user_text: String,
    pub selected_node_ids: Vec<String>,
    pub reply: String,
    pub tool_calls: Vec<Value>,
    pub reasoning: Vec<Value>,
    pub change: Option<Value>,
    pub proposals: Vec<Value>,
    pub error: Option<String>,
    pub cancelled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantHistoryView {
    pub session_id: String,
    pub plan: Option<Value>,
    pub turns: Vec<AssistantTurnView>,
    pub active: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AssistantChatInput {
    #[serde(default)]
    pub canvas_id: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub selected_node_ids: Vec<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub skills: Vec<Value>,
    #[serde(default)]
    pub references: Vec<Value>,
    #[serde(default)]
    pub attachments: Vec<Value>,
}

fn current_session_setting_key(workspace_id: &str, canvas_id: &str) -> String {
    format!("{CURRENT_SESSION_PREFIX}{workspace_id}:{canvas_id}")
}

fn parse_stored_session_id(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return None;
    }
    if let Ok(Value::String(s)) = serde_json::from_str::<Value>(trimmed) {
        let s = s.trim();
        return (!s.is_empty()).then(|| s.to_string());
    }
    Some(trimmed.to_string())
}

fn derive_session_title(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return DEFAULT_SESSION_TITLE.to_string();
    }
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    let title: String = first_line.chars().take(24).collect();
    if title.is_empty() {
        DEFAULT_SESSION_TITLE.to_string()
    } else {
        title
    }
}

pub fn messages_to_turns(messages: Vec<AgentMessageRow>) -> Vec<AssistantTurnView> {
    let mut turns: Vec<AssistantTurnView> = Vec::new();
    let mut pending: Option<AssistantTurnView> = None;

    for msg in messages {
        match msg.role.as_str() {
            "user" => {
                if let Some(prev) = pending.take() {
                    turns.push(prev);
                }
                pending = Some(AssistantTurnView {
                    turn_id: msg.id,
                    user_text: msg.content,
                    selected_node_ids: Vec::new(),
                    reply: String::new(),
                    tool_calls: Vec::new(),
                    reasoning: Vec::new(),
                    change: None,
                    proposals: Vec::new(),
                    error: None,
                    cancelled: false,
                    created_at: msg.created_at,
                });
            }
            "assistant" => {
                if let Some(mut turn) = pending.take() {
                    turn.reply = msg.content;
                    turns.push(turn);
                } else {
                    turns.push(AssistantTurnView {
                        turn_id: msg.id,
                        user_text: String::new(),
                        selected_node_ids: Vec::new(),
                        reply: msg.content,
                        tool_calls: Vec::new(),
                        reasoning: Vec::new(),
                        change: None,
                        proposals: Vec::new(),
                        error: None,
                        cancelled: false,
                        created_at: msg.created_at,
                    });
                }
            }
            _ => {}
        }
    }

    if let Some(last) = pending {
        turns.push(last);
    }
    turns
}

pub fn sanitize_provider_error(err: &ProviderClientError) -> (String, &'static str) {
    match err {
        ProviderClientError::UpstreamStatus { status, .. } => (
            format!(
                "上游文本模型服务返回异常状态（HTTP {status}），请检查模型渠道配置或稍后重试。"
            ),
            "provider_error",
        ),
        ProviderClientError::Outbound(_) => (
            "无法连接配置的模型服务地址，请检查渠道 baseUrl 与网络策略。".to_string(),
            "provider_error",
        ),
        ProviderClientError::Http(e) => {
            if e.is_timeout() {
                (
                    "模型服务响应超时，请稍后重试。".to_string(),
                    "model_request_failed",
                )
            } else {
                (
                    "连接文本模型服务失败，请检查网络或渠道地址。".to_string(),
                    "model_request_failed",
                )
            }
        }
        ProviderClientError::Parse(_) => (
            "解析上游模型返回内容失败，请检查渠道协议是否兼容 OpenAI Chat Completions。"
                .to_string(),
            "provider_error",
        ),
        ProviderClientError::InvalidRedirect => (
            "模型服务地址发生异常重定向，请检查渠道 baseUrl 配置。".to_string(),
            "provider_error",
        ),
        ProviderClientError::PayloadTooLarge => {
            ("模型响应体积超出限制。".to_string(), "provider_error")
        }
        ProviderClientError::Cancelled => ("对话已停止。".to_string(), "turn_interrupted"),
    }
}

impl AgentRuntime {
    pub async fn model_status(&self) -> Option<AssistantModelStatus> {
        resolve_text_model(self.ops.db().data_dir())
            .await
            .ok()
            .map(|resolved| resolved.to_status())
    }

    pub async fn current_session_id(&self, canvas_id: &str) -> Result<Option<String>, AppError> {
        let canvas_id = canvas_id.trim();
        if canvas_id.is_empty() {
            return Ok(None);
        }
        let key = current_session_setting_key(self.ops.workspace_id(), canvas_id);
        let raw = repo::get_system_setting(self.ops.db().pool(), &key)
            .await
            .map_err(AppError::internal)?;
        Ok(parse_stored_session_id(raw))
    }

    pub async fn set_current_session_id(
        &self,
        canvas_id: &str,
        session_id: Option<&str>,
    ) -> Result<(), AppError> {
        let canvas_id = canvas_id.trim();
        if canvas_id.is_empty() {
            return Ok(());
        }
        let key = current_session_setting_key(self.ops.workspace_id(), canvas_id);
        let val = match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sid) => serde_json::to_string(sid).map_err(AppError::internal)?,
            None => "null".to_string(),
        };
        repo::put_system_setting(self.ops.db().pool(), &key, &val, self.ops.workspace_id())
            .await
            .map_err(AppError::internal)
    }

    pub async fn list_canvas_sessions(
        &self,
        canvas_id: &str,
        limit: i64,
    ) -> Result<CanvasSessionList, AppError> {
        let canvas_id = canvas_id.trim();
        let rows = repo::list_agent_sessions_for_canvas(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            canvas_id,
            limit,
        )
        .await
        .map_err(AppError::internal)?;

        let stored = self.current_session_id(canvas_id).await?;
        let current_session_id = stored
            .filter(|sid| rows.iter().any(|r| r.id == *sid))
            .or_else(|| rows.first().map(|r| r.id.clone()));

        let sessions = rows
            .into_iter()
            .map(|r| CanvasSessionSummary {
                session_id: r.id,
                title: r.title,
                updated_at: r.updated_at,
                turn_count: r.turn_count,
            })
            .collect();

        Ok(CanvasSessionList {
            current_session_id,
            sessions,
        })
    }

    pub async fn activate_session(
        &self,
        canvas_id: &str,
        session_id: &str,
    ) -> Result<String, AppError> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err(AppError::bad_request("sessionId 不能为空"));
        }
        let session =
            repo::get_agent_session(self.ops.db().pool(), self.ops.workspace_id(), session_id)
                .await
                .map_err(AppError::internal)?
                .ok_or_else(|| {
                    AppError::not_found("Agent 会话不存在")
                        .with_reason(ErrorReason::Custom("session_not_found".to_string()))
                })?;

        let canvas_id = canvas_id.trim();
        if !canvas_id.is_empty()
            && !session.canvas_project_id.trim().is_empty()
            && session.canvas_project_id.trim() != canvas_id
        {
            return Err(AppError::not_found("该会话不属于当前画布")
                .with_reason(ErrorReason::Custom("session_not_found".to_string())));
        }

        let effective_canvas = if !canvas_id.is_empty() {
            canvas_id
        } else {
            session.canvas_project_id.trim()
        };
        if !effective_canvas.is_empty() {
            self.set_current_session_id(effective_canvas, Some(&session.id))
                .await?;
        }
        Ok(session.id)
    }

    pub async fn delete_session(
        &self,
        session_id: &str,
        canvas_id: Option<&str>,
    ) -> Result<DeleteSessionResult, AppError> {
        let session =
            repo::get_agent_session(self.ops.db().pool(), self.ops.workspace_id(), session_id)
                .await
                .map_err(AppError::internal)?
                .ok_or_else(|| {
                    AppError::not_found("Agent 会话不存在")
                        .with_reason(ErrorReason::Custom("session_not_found".to_string()))
                })?;

        if canvas_id
            .is_some_and(|id| !id.trim().is_empty() && id.trim() != session.canvas_project_id)
        {
            return Err(AppError::not_found("该会话不属于此画布"));
        }
        repo::delete_agent_session(self.ops.db().pool(), self.ops.workspace_id(), &session.id)
            .await
            .map_err(|err| match err {
                beeftv_db::DbError::Conflict(msg) => AppError::conflict(msg),
                _ => AppError::internal(err),
            })?;

        let effective_canvas = canvas_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| session.canvas_project_id.trim());

        let next_current = if !effective_canvas.is_empty() {
            let remaining = repo::list_agent_sessions_for_canvas(
                self.ops.db().pool(),
                self.ops.workspace_id(),
                effective_canvas,
                50,
            )
            .await
            .map_err(AppError::internal)?;

            let stored = self.current_session_id(effective_canvas).await?;
            let resolved = stored
                .filter(|sid| sid != &session.id && remaining.iter().any(|r| r.id == *sid))
                .or_else(|| remaining.first().map(|r| r.id.clone()));

            self.set_current_session_id(effective_canvas, resolved.as_deref())
                .await?;
            resolved
        } else {
            None
        };

        Ok(DeleteSessionResult {
            deleted: true,
            session_id: session.id,
            current_session_id: next_current,
        })
    }

    pub async fn get_history(
        &self,
        canvas_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<AssistantHistoryView, AppError> {
        let canvas_id = canvas_id.map(str::trim).filter(|s| !s.is_empty());
        let explicit_sid = session_id.map(str::trim).filter(|s| !s.is_empty());

        let resolved_session: Option<AgentSessionRow> = if let Some(sid) = explicit_sid {
            repo::get_agent_session(self.ops.db().pool(), self.ops.workspace_id(), sid)
                .await
                .map_err(AppError::internal)?
        } else if let Some(cid) = canvas_id {
            let from_setting = match self.current_session_id(cid).await? {
                Some(sid) => {
                    repo::get_agent_session(self.ops.db().pool(), self.ops.workspace_id(), &sid)
                        .await
                        .map_err(AppError::internal)?
                        .filter(|s| {
                            s.canvas_project_id.trim().is_empty()
                                || s.canvas_project_id.trim() == cid
                        })
                }
                None => None,
            };
            if from_setting.is_some() {
                from_setting
            } else {
                let latest = repo::list_agent_sessions_for_canvas(
                    self.ops.db().pool(),
                    self.ops.workspace_id(),
                    cid,
                    1,
                )
                .await
                .map_err(AppError::internal)?;
                if let Some(first) = latest.first() {
                    repo::get_agent_session(
                        self.ops.db().pool(),
                        self.ops.workspace_id(),
                        &first.id,
                    )
                    .await
                    .map_err(AppError::internal)?
                } else {
                    None
                }
            }
        } else {
            None
        };

        let Some(session) = resolved_session else {
            return Ok(AssistantHistoryView {
                session_id: String::new(),
                plan: None,
                turns: Vec::new(),
                active: None,
            });
        };

        if canvas_id.is_some_and(|cid| cid != session.canvas_project_id) {
            return Err(AppError::not_found("该会话不属于此画布"));
        }
        let messages = repo::list_agent_messages_after(self.ops.db().pool(), &session.id, 0)
            .await
            .map_err(AppError::internal)?;
        let turns = messages_to_turns(messages);

        Ok(AssistantHistoryView {
            session_id: session.id,
            plan: None,
            turns,
            active: None,
        })
    }

    pub async fn resolve_or_create_chat_session(
        &self,
        canvas_id: &str,
        requested_session_id: Option<&str>,
        first_message: &str,
    ) -> Result<AgentSessionRow, AppError> {
        let canvas_id = canvas_id.trim();
        if let Some(id) = requested_session_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let session = self.get_session(id).await?;
            if session.canvas_project_id != canvas_id || session.status != "active" {
                return Err(AppError::not_found("该会话不属于此画布"));
            }
            self.set_current_session_id(canvas_id, Some(id)).await?;
            return Ok(session);
        }
        if let Some(id) = self.current_session_id(canvas_id).await?
            && let Some(existing) =
                repo::get_agent_session(self.ops.db().pool(), self.ops.workspace_id(), &id)
                    .await
                    .map_err(AppError::internal)?
            && existing.canvas_project_id == canvas_id
            && existing.status == "active"
        {
            return Ok(existing);
        }
        let created = self
            .create_session(
                derive_session_title(first_message),
                canvas_id.to_string(),
                String::new(),
                String::new(),
                500,
            )
            .await?;
        if !canvas_id.is_empty() {
            self.set_current_session_id(canvas_id, Some(&created.id))
                .await?;
        }
        Ok(created)
    }

    pub fn workspace_ops(&self) -> &beeftv_ops::WorkspaceOps {
        &self.ops
    }

    pub async fn track_turn(
        &self,
        turn: &beeftv_db::repo_turns::Turn,
    ) -> (ActiveChatGuard, watch::Receiver<bool>) {
        let id = Uuid::new_v4();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_chats.write().await.push(ActiveChatHandle {
            id,
            canvas_id: turn.canvas_id.clone(),
            session_id: turn.session_id.clone(),
            request_id: Some(turn.request_id.clone()),
            cancel_tx,
        });
        (
            ActiveChatGuard {
                handles: self.active_chats.clone(),
                id,
            },
            cancel_rx,
        )
    }

    pub async fn publish_message(&self, msg: &AgentMessageRow) {
        self.emit(&msg.session_id, msg.seq, "message", serde_json::json!(msg))
            .await;
    }

    pub async fn cancel_chat(
        &self,
        canvas_id: Option<&str>,
        session_id: Option<&str>,
        request_id: Option<&str>,
    ) -> &'static str {
        let req_id = request_id.map(str::trim).filter(|s| !s.is_empty());
        let sess_id = session_id.map(str::trim).filter(|s| !s.is_empty());
        let cid = canvas_id.map(str::trim).filter(|s| !s.is_empty());

        let guard = self.active_chats.read().await;
        let mut stopped = false;
        for handle in guard.iter() {
            let matched = (req_id.is_some() || sess_id.is_some() || cid.is_some())
                && req_id.is_none_or(|rid| handle.request_id.as_deref() == Some(rid))
                && sess_id.is_none_or(|sid| handle.session_id == sid)
                && cid.is_none_or(|c| handle.canvas_id == c);
            if matched {
                let _ = handle.cancel_tx.send(true);
                stopped = true;
            }
        }
        if stopped { "stopped" } else { "finished" }
    }
}
