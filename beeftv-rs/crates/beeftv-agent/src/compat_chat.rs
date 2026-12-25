//! 前端 `/api/assistant/*` 兼容层能力：
//! - 按画布维度的会话列表、当前会话管理（`system_settings`）、激活与级联删除
//! - 历史消息聚合为 `AssistantTurn[]`
//! - 基于 `data_dir/model-config.json` 真实文本渠道的 NDJSON 流式对话与取消控制

use crate::model_config::{resolve_text_model, AssistantModelStatus};
use crate::AgentRuntime;
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::models::{AgentMessageRow, AgentSessionRow};
use beeftv_db::repo;
use beeftv_providers::client::{
    stream_openai_chat_completions, ChatMessage, ProviderClientError, SafeHttpClient,
    TextGenerationRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch, RwLock};
use uuid::Uuid;

const CURRENT_SESSION_PREFIX: &str = "assistant_current_session:";
const DEFAULT_SESSION_TITLE: &str = "新创作会话";
const MAX_HISTORY_MESSAGES: usize = 20;

#[derive(Debug, Clone)]
pub(crate) struct ActiveChatHandle {
    pub id: Uuid,
    pub canvas_id: String,
    pub session_id: String,
    pub request_id: Option<String>,
    pub cancel_tx: watch::Sender<bool>,
}

struct ActiveChatGuard {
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

#[derive(Debug, Clone, Deserialize, Default)]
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

fn build_chat_messages(
    sys_prompt: String,
    history: &[AgentMessageRow],
    user_message: &str,
) -> Vec<ChatMessage> {
    let mut out = vec![ChatMessage {
        role: "system".to_string(),
        content: sys_prompt,
    }];

    let start_idx = history.len().saturating_sub(MAX_HISTORY_MESSAGES);
    for msg in &history[start_idx..] {
        if matches!(msg.role.as_str(), "user" | "assistant") && !msg.content.trim().is_empty() {
            out.push(ChatMessage {
                role: msg.role.clone(),
                content: msg.content.clone(),
            });
        }
    }

    out.push(ChatMessage {
        role: "user".to_string(),
        content: user_message.to_string(),
    });
    out
}

fn sanitize_provider_error(err: &ProviderClientError) -> (String, &'static str) {
    match err {
        ProviderClientError::UpstreamStatus { status, .. } => (
            format!("上游文本模型服务返回异常状态（HTTP {status}），请检查模型渠道配置或稍后重试。"),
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
            "解析上游模型返回内容失败，请检查渠道协议是否兼容 OpenAI Chat Completions。".to_string(),
            "provider_error",
        ),
        ProviderClientError::InvalidRedirect => (
            "模型服务地址发生异常重定向，请检查渠道 baseUrl 配置。".to_string(),
            "provider_error",
        ),
        ProviderClientError::PayloadTooLarge => (
            "模型响应体积超出限制。".to_string(),
            "provider_error",
        ),
        ProviderClientError::Cancelled => ("对话已停止。".to_string(), "turn_interrupted"),
    }
}

async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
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
        repo::put_system_setting(
            self.ops.db().pool(),
            &key,
            &val,
            self.ops.workspace_id(),
        )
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
        let session = repo::get_agent_session(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            session_id,
        )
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
        let session = repo::get_agent_session(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            session_id,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| {
            AppError::not_found("Agent 会话不存在")
                .with_reason(ErrorReason::Custom("session_not_found".to_string()))
        })?;

        repo::delete_agent_session(self.ops.db().pool(), self.ops.workspace_id(), &session.id)
            .await
            .map_err(AppError::internal)?;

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

    async fn resolve_or_create_chat_session(
        &self,
        canvas_id: &str,
        requested_session_id: Option<&str>,
        first_message: &str,
    ) -> Result<AgentSessionRow, AppError> {
        let canvas_id = canvas_id.trim();
        if let Some(sid) = requested_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(existing) = repo::get_agent_session(
                self.ops.db().pool(),
                self.ops.workspace_id(),
                sid,
            )
            .await
            .map_err(AppError::internal)?
        {
            if !canvas_id.is_empty() {
                let _ = self.set_current_session_id(canvas_id, Some(&existing.id)).await;
            }
            return Ok(existing);
        }

        if !canvas_id.is_empty()
            && let Some(cur_sid) = self.current_session_id(canvas_id).await?
            && let Some(existing) = repo::get_agent_session(
                self.ops.db().pool(),
                self.ops.workspace_id(),
                &cur_sid,
            )
            .await
            .map_err(AppError::internal)?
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

    pub async fn start_chat_stream(
        &self,
        input: AssistantChatInput,
    ) -> Result<mpsc::Receiver<String>, AppError> {
        let message = input.message.trim().to_string();
        if message.is_empty() {
            return Err(AppError::bad_request("消息内容不能为空"));
        }

        let canvas_id = input.canvas_id.trim().to_string();
        let session = self
            .resolve_or_create_chat_session(&canvas_id, input.session_id.as_deref(), &message)
            .await?;
        let session_id = session.id.clone();

        let (tx, rx) = mpsc::channel::<String>(64);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let handle_id = Uuid::new_v4();
        {
            let mut active = self.active_chats.write().await;
            active.push(ActiveChatHandle {
                id: handle_id,
                canvas_id: canvas_id.clone(),
                session_id: session_id.clone(),
                request_id: input
                    .request_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                cancel_tx,
            });
        }

        let runtime = self.clone();
        let selected_node_ids = input.selected_node_ids;
        let permission_mode = input.permission_mode;
        let skills = input.skills;

        tokio::spawn(async move {
            let _guard = ActiveChatGuard {
                handles: Arc::clone(&runtime.active_chats),
                id: handle_id,
            };

            let fallback_turn_id = Uuid::new_v4().to_string();

            // 1. 立即下发 session 事件，让前端锚定当前会话 ID
            let session_line = format!(
                "{}\n",
                json!({
                    "type": "session",
                    "sessionId": session_id
                })
            );
            if tx.send(session_line).await.is_err() {
                return;
            }

            // 2. 从 data_dir/model-config.json 解析用户配置的文本模型及渠道
            let resolved_model = match resolve_text_model(runtime.ops.db().data_dir()).await {
                Ok(m) => m,
                Err(err) => {
                    let end_line = format!(
                        "{}\n",
                        json!({
                            "type": "turn_end",
                            "turnId": fallback_turn_id,
                            "sessionId": session_id,
                            "permissionMode": permission_mode,
                            "reply": "",
                            "toolCalls": [],
                            "reasoning": [],
                            "change": null,
                            "proposals": [],
                            "error": err.message(),
                            "errorReason": err.reason(),
                            "cancelled": false
                        })
                    );
                    let _ = tx.send(end_line).await;
                    return;
                }
            };

            // 3. 拼装富画布上下文（真实节点详情 + 已启用技能）+ 最近对话历史 + 本轮用户消息
            let canvas_ctx = if !canvas_id.is_empty() {
                runtime.ops.get_canvas_summary(&canvas_id).await.ok()
            } else {
                None
            };
            let raw_canvas_doc = if !canvas_id.is_empty() {
                runtime
                    .ops
                    .get_canvas_raw_json(&canvas_id)
                    .await
                    .ok()
                    .and_then(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
            } else {
                None
            };
            let sys_prompt = crate::canvas_ops_exec::build_rich_system_prompt(
                &runtime.ops,
                canvas_ctx.as_ref(),
                raw_canvas_doc.as_ref(),
                &selected_node_ids,
                &skills,
                permission_mode.as_deref(),
            )
            .await;
            let history_msgs = repo::list_agent_messages_after(
                runtime.ops.db().pool(),
                &session_id,
                0,
            )
            .await
            .unwrap_or_default();

            let chat_messages = build_chat_messages(sys_prompt, &history_msgs, &message);

            let client = match SafeHttpClient::from_env() {
                Ok(c) => c,
                Err(_) => {
                    let end_line = format!(
                        "{}\n",
                        json!({
                            "type": "turn_end",
                            "turnId": fallback_turn_id,
                            "sessionId": session_id,
                            "permissionMode": permission_mode,
                            "reply": "",
                            "toolCalls": [],
                            "reasoning": [],
                            "change": null,
                            "proposals": [],
                            "error": "初始化安全 HTTP 客户端失败，请稍后重试。",
                            "errorReason": "provider_error",
                            "cancelled": false
                        })
                    );
                    let _ = tx.send(end_line).await;
                    return;
                }
            };

            let text_req = TextGenerationRequest {
                base_url: resolved_model.base_url.clone(),
                api_key: resolved_model.api_key.clone(),
                model: resolved_model.model.clone(),
                messages: chat_messages,
                temperature: Some(0.7),
            };

            let accumulated = Arc::new(Mutex::new(String::new()));
            let acc_cb = Arc::clone(&accumulated);
            let tx_cb = tx.clone();
            let cancel_cb = cancel_rx.clone();

            let stream_fut = stream_openai_chat_completions(&client, &text_req, move |delta| {
                let acc = Arc::clone(&acc_cb);
                let tx_line = tx_cb.clone();
                let is_cancelled = *cancel_cb.borrow();
                async move {
                    if is_cancelled {
                        return Err(ProviderClientError::Cancelled);
                    }
                    if let Ok(mut buf) = acc.lock() {
                        buf.push_str(&delta);
                    }
                    let delta_line =
                        format!("{}\n", json!({ "type": "text_delta", "delta": delta }));
                    let _ = tx_line.send(delta_line).await;
                    Ok(())
                }
            });

            let outcome = tokio::select! {
                res = stream_fut => res,
                _ = wait_for_cancel(&mut cancel_rx) => Err(ProviderClientError::Cancelled),
            };

            match outcome {
                Ok(raw_reply) => {
                    let (reply_text, canvas_change) =
                        crate::canvas_ops_exec::extract_and_apply_canvas_ops(
                            &runtime.ops,
                            &canvas_id,
                            permission_mode.as_deref(),
                            raw_reply,
                        )
                        .await;
                    // 持久化 user 与 assistant 消息，并用 user_msg.id 作为稳定 turnId，保证 history 回读无重复回合
                    let user_msg = repo::append_agent_message(
                        runtime.ops.db().pool(),
                        runtime.ops.workspace_id(),
                        &session_id,
                        "user",
                        message.clone(),
                        0,
                    )
                    .await
                    .ok()
                    .flatten();

                    let assistant_msg = repo::append_agent_message(
                        runtime.ops.db().pool(),
                        runtime.ops.workspace_id(),
                        &session_id,
                        "assistant",
                        reply_text.clone(),
                        1,
                    )
                    .await
                    .ok()
                    .flatten();

                    if session.title.trim().is_empty() || session.title == DEFAULT_SESSION_TITLE {
                        let new_title = derive_session_title(&message);
                        let _ = repo::update_agent_session_title(
                            runtime.ops.db().pool(),
                            runtime.ops.workspace_id(),
                            &session_id,
                            &new_title,
                        )
                        .await;
                    }

                    if let Some(ref u) = user_msg {
                        runtime
                            .emit(&session_id, u.seq, "message", json!(u))
                            .await;
                    }
                    if let Some(ref a) = assistant_msg {
                        runtime
                            .emit(&session_id, a.seq, "message", json!(a))
                            .await;
                    }

                    let turn_id = user_msg
                        .as_ref()
                        .map(|m| m.id.clone())
                        .unwrap_or(fallback_turn_id);

                    let snapshot_line = format!(
                        "{}\n",
                        json!({
                            "type": "text_snapshot",
                            "text": reply_text
                        })
                    );
                    let _ = tx.send(snapshot_line).await;

                    let end_line = format!(
                        "{}\n",
                        json!({
                            "type": "turn_end",
                            "turnId": turn_id,
                            "sessionId": session_id,
                            "permissionMode": permission_mode,
                            "reply": reply_text,
                            "toolCalls": [],
                            "reasoning": [],
                            "change": canvas_change,
                            "proposals": [],
                            "error": null,
                            "cancelled": false
                        })
                    );
                    let _ = tx.send(end_line).await;
                }
                Err(ProviderClientError::Cancelled) => {
                    let partial = accumulated
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    let end_line = format!(
                        "{}\n",
                        json!({
                            "type": "turn_end",
                            "turnId": fallback_turn_id,
                            "sessionId": session_id,
                            "permissionMode": permission_mode,
                            "reply": partial,
                            "toolCalls": [],
                            "reasoning": [],
                            "change": null,
                            "proposals": [],
                            "error": null,
                            "cancelled": true
                        })
                    );
                    let _ = tx.send(end_line).await;
                }
                Err(err) => {
                    let (safe_msg, error_reason) = sanitize_provider_error(&err);
                    tracing::warn!(
                        session_id = %session_id,
                        reason = error_reason,
                        "assistant chat upstream call failed"
                    );
                    let end_line = format!(
                        "{}\n",
                        json!({
                            "type": "turn_end",
                            "turnId": fallback_turn_id,
                            "sessionId": session_id,
                            "permissionMode": permission_mode,
                            "reply": "",
                            "toolCalls": [],
                            "reasoning": [],
                            "change": null,
                            "proposals": [],
                            "error": safe_msg,
                            "errorReason": error_reason,
                            "cancelled": false
                        })
                    );
                    let _ = tx.send(end_line).await;
                }
            }
        });

        Ok(rx)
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
            let matched = if let Some(rid) = req_id {
                handle.request_id.as_deref() == Some(rid)
            } else if let Some(sid) = sess_id {
                handle.session_id == sid
            } else if let Some(c) = cid {
                handle.canvas_id == c
            } else {
                true
            };
            if matched {
                let _ = handle.cancel_tx.send(true);
                stopped = true;
            }
        }
        if stopped {
            "stopped"
        } else {
            "finished"
        }
    }
}
