//! 原生 Rust Durable Agent 运行时（1:1 替代原 Bun `agent-host/`）。
//!
//! 核心能力：
//! - Durable 会话与递增 `seq` 消息持久化（支持 `?after=<seq>` / `Last-Event-ID` 断线恢复）
//! - 预算守卫（`spent_budget_cents < max_budget_cents`）
//! - 只读画布摘要上下文注入 + 提案审批闸门（`pending -> applied / rejected`），绝不未经审批破坏画布

mod canvas_ops_exec;
mod compat_chat;
mod model_config;
mod tools;

pub use canvas_ops_exec::{build_rich_system_prompt, extract_and_apply_canvas_ops};
pub use compat_chat::{
    AssistantChatInput, AssistantHistoryView, AssistantTurnView, CanvasSessionList,
    CanvasSessionSummary, DeleteSessionResult,
};
pub use model_config::{resolve_text_model, AssistantModelStatus, ResolvedTextModel};
pub use tools::public_tool_catalog;

use beeftv_core::{crypto, AppError};
use beeftv_db::{
    models::{AgentMessageRow, AgentProposalRow, AgentSessionRow, SkillRow},
    repo::{self, CreateTaskInput},
};
use beeftv_ops::WorkspaceOps;
use beeftv_providers::client::{chat_completions_with_tools, SafeHttpClient};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

const MAX_TOOL_STEPS: usize = 6;
const SKILL_PIN_PREFIX: &str = "assistant_session_skills:";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStreamEvent {
    pub seq: i64,
    pub event: String,
    pub data: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTurnReply {
    pub user_message: AgentMessageRow,
    pub assistant_message: AgentMessageRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<AgentProposalRow>,
    #[serde(default)]
    pub proposals: Vec<AgentProposalRow>,
    #[serde(default)]
    pub active_skills: Vec<String>,
    pub spent_budget_cents: i64,
    pub max_budget_cents: i64,
}

#[derive(Clone)]
pub struct AgentRuntime {
    pub(crate) ops: WorkspaceOps,
    streams: Arc<RwLock<HashMap<String, broadcast::Sender<AgentStreamEvent>>>>,
    pub(crate) active_chats: Arc<RwLock<Vec<compat_chat::ActiveChatHandle>>>,
}

impl AgentRuntime {
    pub fn new(ops: WorkspaceOps) -> Self {
        Self {
            ops,
            streams: Arc::new(RwLock::new(HashMap::new())),
            active_chats: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub async fn create_session(
        &self,
        title: String,
        canvas_project_id: String,
        provider: String,
        model: String,
        max_budget_cents: i64,
    ) -> Result<AgentSessionRow, AppError> {
        let budget = if max_budget_cents <= 0 {
            500
        } else {
            max_budget_cents
        };
        repo::create_agent_session(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            title,
            canvas_project_id,
            provider,
            model,
            budget,
        )
        .await
        .map_err(AppError::internal)
    }

    pub async fn list_sessions(&self, limit: i64) -> Result<Vec<AgentSessionRow>, AppError> {
        repo::list_agent_sessions(self.ops.db().pool(), self.ops.workspace_id(), limit)
            .await
            .map_err(AppError::internal)
    }

    pub async fn get_session(&self, session_id: &str) -> Result<AgentSessionRow, AppError> {
        repo::get_agent_session(self.ops.db().pool(), self.ops.workspace_id(), session_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("Agent 会话不存在"))
    }

    pub async fn list_messages_after(
        &self,
        session_id: &str,
        after_seq: i64,
    ) -> Result<Vec<AgentMessageRow>, AppError> {
        let _session = self.get_session(session_id).await?;
        repo::list_agent_messages_after(self.ops.db().pool(), session_id, after_seq)
            .await
            .map_err(AppError::internal)
    }

    pub async fn subscribe_events(
        &self,
        session_id: &str,
    ) -> broadcast::Receiver<AgentStreamEvent> {
        let mut guard = self.streams.write().await;
        guard.retain(|id, tx| id == session_id || tx.receiver_count() > 0);
        let tx = guard
            .entry(session_id.to_string())
            .or_insert_with(|| broadcast::channel(128).0);
        tx.subscribe()
    }

    pub(crate) async fn emit(&self, session_id: &str, seq: i64, event: &str, data: Value) {
        let mut guard = self.streams.write().await;
        if let Some(tx) = guard.get(session_id) {
            let _ = tx.send(AgentStreamEvent {
                seq,
                event: event.to_string(),
                data: data.to_string(),
            });
        }
        guard.retain(|_, tx| tx.receiver_count() > 0);
    }

    pub async fn get_pinned_skill_ids(&self, session_id: &str) -> Result<Vec<String>, AppError> {
        let _ = self.get_session(session_id).await?;
        let key = format!("{SKILL_PIN_PREFIX}{session_id}");
        let raw = repo::get_system_setting(self.ops.db().pool(), &key)
            .await
            .map_err(AppError::internal)?;
        let ids = raw
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default();
        Ok(ids)
    }

    pub async fn set_pinned_skill_ids(
        &self,
        session_id: &str,
        skill_ids: Vec<String>,
    ) -> Result<Vec<String>, AppError> {
        let _ = self.get_session(session_id).await?;
        let cleaned: Vec<String> = skill_ids
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let key = format!("{SKILL_PIN_PREFIX}{session_id}");
        let serialized = serde_json::to_string(&cleaned).map_err(AppError::internal)?;
        repo::put_system_setting(
            self.ops.db().pool(),
            &key,
            &serialized,
            self.ops.workspace_id(),
        )
        .await
        .map_err(AppError::internal)?;
        Ok(cleaned)
    }

    async fn resolve_active_skills(&self, session_id: &str) -> Vec<SkillRow> {
        let all = self.ops.list_skills().await.unwrap_or_default();
        let pinned = self.get_pinned_skill_ids(session_id).await.unwrap_or_default();
        if pinned.is_empty() {
            all.into_iter().filter(|s| s.status == 1).collect()
        } else {
            all.into_iter()
                .filter(|s| s.status == 1 && pinned.iter().any(|p| p == &s.id))
                .collect()
        }
    }

    /// 发送用户消息并执行带技能上下文注入与多轮工具编排的 Durable Agent 推理。
    pub async fn send_message(
        &self,
        session_id: &str,
        content: String,
    ) -> Result<AgentTurnReply, AppError> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(AppError::bad_request("消息内容不能为空"));
        }

        let session = self.get_session(session_id).await?;
        if session.max_budget_cents > 0 && session.spent_budget_cents >= session.max_budget_cents {
            return Err(AppError::new(
                429,
                format!(
                    "当前会话预算已耗尽（已用 {} / 上限 {} 分）",
                    session.spent_budget_cents, session.max_budget_cents
                ),
            ));
        }

        let user_msg = repo::append_agent_message(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            session_id,
            "user",
            trimmed.to_string(),
            0,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("Agent 会话不存在"))?;

        self.emit(session_id, user_msg.seq, "message", json!(user_msg))
            .await;

        let canvas_context = if !session.canvas_project_id.trim().is_empty() {
            self.ops
                .get_canvas_summary(&session.canvas_project_id)
                .await
                .ok()
        } else {
            None
        };
        let active_skills = self.resolve_active_skills(session_id).await;
        let active_skill_names: Vec<String> = active_skills.iter().map(|s| s.name.clone()).collect();

        let provider_lower = session.provider.trim().to_ascii_lowercase();
        let mut proposals = Vec::new();
        let (reply_text, cost_cents) = if provider_lower.is_empty() || provider_lower == "mock" {
            let ctx_desc = match &canvas_context {
                Some(c) => format!("当前画布「{}」共有 {} 个节点。", c.title, c.node_count),
                None => "当前会话未绑定画布。".to_string(),
            };
            let skill_desc = if active_skill_names.is_empty() {
                String::new()
            } else {
                format!("已激活技能：{}。", active_skill_names.join("、"))
            };
            if !session.canvas_project_id.trim().is_empty() && should_propose_canvas_node(trimmed) {
                let node_id = format!("agent-node-{}", &Uuid::new_v4().to_string()[..8]);
                let patch = json!({
                    "id": node_id,
                    "type": "storyboard",
                    "data": {
                        "label": trimmed.chars().take(24).collect::<String>(),
                        "prompt": trimmed,
                        "createdBy": "beeftv-agent"
                    }
                });
                let p = repo::create_agent_proposal(
                    self.ops.db().pool(),
                    self.ops.workspace_id(),
                    session_id,
                    session.canvas_project_id.clone(),
                    "add_node".to_string(),
                    format!("向画布新增分镜节点：{node_id}"),
                    patch.to_string(),
                )
                .await
                .map_err(AppError::internal)?;
                proposals.push(p);
            }
            (format!("已收到创作指令：「{trimmed}」。{ctx_desc}{skill_desc}"), 1)
        } else {
            let (text, created_props, steps_used) = self
                .run_tool_orchestration_loop(
                    &session,
                    canvas_context.as_ref(),
                    &active_skills,
                    trimmed,
                )
                .await?;
            proposals = created_props;
            (text, (steps_used as i64).max(1) * 2)
        };

        let assistant_msg = repo::append_agent_message(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            session_id,
            "assistant",
            reply_text,
            cost_cents,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("Agent 会话不存在"))?;

        self.emit(
            session_id,
            assistant_msg.seq,
            "message",
            json!(assistant_msg),
        )
        .await;
        for p in &proposals {
            self.emit(session_id, assistant_msg.seq, "proposal", json!(p))
                .await;
        }

        let updated_session = self.get_session(session_id).await?;
        Ok(AgentTurnReply {
            user_message: user_msg,
            assistant_message: assistant_msg,
            proposal: proposals.first().cloned(),
            proposals,
            active_skills: active_skill_names,
            spent_budget_cents: updated_session.spent_budget_cents,
            max_budget_cents: updated_session.max_budget_cents,
        })
    }

    async fn run_tool_orchestration_loop(
        &self,
        session: &AgentSessionRow,
        canvas_ctx: Option<&beeftv_ops::CanvasSummaryView>,
        active_skills: &[SkillRow],
        user_prompt: &str,
    ) -> Result<(String, Vec<AgentProposalRow>, usize), AppError> {
        let setting = repo::find_provider_setting_by_provider(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            &session.provider,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| {
            AppError::bad_request(format!("未找到已启用的渠道配置: {}", session.provider))
        })?;

        let api_key = if setting.api_key_encrypted.is_empty() {
            String::new()
        } else {
            crypto::decrypt(self.ops.db().data_dir(), &setting.api_key_encrypted)
                .map_err(AppError::internal)?
        };

        let model = if !session.model.trim().is_empty() {
            session.model.trim().to_string()
        } else {
            setting.default_model.trim().to_string()
        };

        let mut sys_prompt = match canvas_ctx {
            Some(c) => format!(
                "你是 BeefTV 创作助手。当前画布「{}」(id={}, revision={}) 包含 {} 个节点。\n\
                 涉及修改画布或发起生成任务时，请调用 propose_* 工具创建待审批提案，不要声称已经直接修改。",
                c.title, c.id, c.revision, c.node_count
            ),
            None => "你是 BeefTV 短剧与分镜创作助手。写操作必须通过 propose_* 工具发起审批提案。"
                .to_string(),
        };
        if !active_skills.is_empty() {
            sys_prompt.push_str("\n\n## 已激活技能规则\n");
            for skill in active_skills {
                sys_prompt.push_str(&format!(
                    "\n### {} ({})\n{}\n",
                    skill.name,
                    skill.version_label,
                    skill.instruction.chars().take(1500).collect::<String>()
                ));
            }
        }

        let mut messages = vec![
            json!({ "role": "system", "content": sys_prompt }),
            json!({ "role": "user", "content": user_prompt }),
        ];
        let tool_defs = tools::tool_definitions();
        let client = SafeHttpClient::from_env().map_err(AppError::internal)?;
        let mut created_proposals = Vec::new();
        let mut steps_used = 0usize;

        for step in 0..MAX_TOOL_STEPS {
            steps_used = step + 1;
            let resp = chat_completions_with_tools(
                &client,
                &setting.base_url,
                &api_key,
                &model,
                &messages,
                &tool_defs,
                Some(0.7),
            )
            .await
            .map_err(|e| AppError::new(502, format!("上游模型调用失败: {e}")))?;

            if resp.tool_calls.is_empty() {
                return Ok((resp.content, created_proposals, steps_used));
            }

            let assistant_tool_calls: Vec<Value> = resp
                .tool_calls
                .iter()
                .map(|tc| {
                    json!({
                        "id": tc.id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": tc.arguments.to_string()
                        }
                    })
                })
                .collect();
            messages.push(json!({
                "role": "assistant",
                "content": if resp.content.is_empty() { Value::Null } else { Value::String(resp.content.clone()) },
                "tool_calls": assistant_tool_calls
            }));

            for tc in resp.tool_calls {
                self.emit(
                    &session.id,
                    session.last_seq,
                    "tool_call",
                    json!({ "id": tc.id, "name": tc.name, "arguments": tc.arguments }),
                )
                .await;

                let tool_result_val = if tools::is_mutating_tool(&tc.name) {
                    match tools::build_mutation_proposal(
                        &tc.name,
                        &tc.arguments,
                        &session.canvas_project_id,
                    ) {
                        Ok((action_type, canvas_id, summary, patch)) => {
                            let proposal = repo::create_agent_proposal(
                                self.ops.db().pool(),
                                self.ops.workspace_id(),
                                &session.id,
                                canvas_id,
                                action_type,
                                summary,
                                patch.to_string(),
                            )
                            .await
                            .map_err(AppError::internal)?;
                            let pid = proposal.id.clone();
                            created_proposals.push(proposal);
                            json!({ "status": "pending_approval", "proposalId": pid })
                        }
                        Err(err) => json!({ "error": err }),
                    }
                } else {
                    match tools::execute_read_tool(
                        &self.ops,
                        &tc.name,
                        &tc.arguments,
                        &session.canvas_project_id,
                    )
                    .await
                    {
                        Ok(data) => data,
                        Err(err) => json!({ "error": err }),
                    }
                };

                self.emit(
                    &session.id,
                    session.last_seq,
                    "tool_result",
                    json!({ "id": tc.id, "name": tc.name, "result": tool_result_val }),
                )
                .await;

                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tc.id,
                    "content": tool_result_val.to_string()
                }));
            }
        }

        Ok((
            format!(
                "已执行 {MAX_TOOL_STEPS} 步工具调用，并生成 {} 条待审批提案。",
                created_proposals.len()
            ),
            created_proposals,
            steps_used,
        ))
    }

    pub async fn list_proposals(&self, session_id: &str) -> Result<Vec<AgentProposalRow>, AppError> {
        let _session = self.get_session(session_id).await?;
        repo::list_agent_proposals(self.ops.db().pool(), self.ops.workspace_id(), session_id)
            .await
            .map_err(AppError::internal)
    }

    /// 审批并原子应用画布修改提案。
    pub async fn approve_proposal(&self, proposal_id: &str) -> Result<AgentProposalRow, AppError> {
        let proposal = repo::get_agent_proposal(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            proposal_id,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("提案不存在"))?;

        if proposal.status != "pending" {
            return Err(AppError::conflict(format!(
                "提案当前状态为 {}，无法重复审批",
                proposal.status
            )));
        }

        let result_json = match proposal.action_type.as_str() {
            "add_node" if !proposal.canvas_project_id.trim().is_empty() => {
                let node: Value = serde_json::from_str(&proposal.patch_json)
                    .map_err(|_| AppError::bad_request("提案 patchJson 格式无效"))?;
                let updated_canvas = self
                    .ops
                    .apply_canvas_node_patch(&proposal.canvas_project_id, node)
                    .await?;
                json!({
                    "canvasProjectId": updated_canvas.id,
                    "revision": updated_canvas.revision
                })
                .to_string()
            }
            "update_node" if !proposal.canvas_project_id.trim().is_empty() => {
                let payload: Value = serde_json::from_str(&proposal.patch_json)
                    .map_err(|_| AppError::bad_request("提案 patchJson 格式无效"))?;
                let node_id = payload
                    .get("nodeId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AppError::bad_request("提案缺少 nodeId"))?;
                let patch = payload
                    .get("patch")
                    .cloned()
                    .ok_or_else(|| AppError::bad_request("提案缺少 patch"))?;
                let updated_canvas = self
                    .ops
                    .update_canvas_node(&proposal.canvas_project_id, node_id, patch)
                    .await?;
                json!({
                    "canvasProjectId": updated_canvas.id,
                    "revision": updated_canvas.revision
                })
                .to_string()
            }
            "delete_node" if !proposal.canvas_project_id.trim().is_empty() => {
                let payload: Value = serde_json::from_str(&proposal.patch_json)
                    .map_err(|_| AppError::bad_request("提案 patchJson 格式无效"))?;
                let node_id = payload
                    .get("nodeId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AppError::bad_request("提案缺少 nodeId"))?;
                let updated_canvas = self
                    .ops
                    .delete_canvas_node(&proposal.canvas_project_id, node_id)
                    .await?;
                json!({
                    "canvasProjectId": updated_canvas.id,
                    "revision": updated_canvas.revision,
                    "deletedNodeId": node_id
                })
                .to_string()
            }
            "create_task" => {
                let payload: Value = serde_json::from_str(&proposal.patch_json)
                    .map_err(|_| AppError::bad_request("提案 patchJson 格式无效"))?;
                let task = self
                    .ops
                    .create_task(CreateTaskInput {
                        project_id: payload
                            .get("projectId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        client_operation_id: Some(format!("agent-prop-{}", proposal.id)),
                        task_type: payload
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("text")
                            .to_string(),
                        prompt: payload
                            .get("prompt")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        operation: "assistant_proposal".to_string(),
                        provider: payload
                            .get("provider")
                            .and_then(Value::as_str)
                            .unwrap_or("mock")
                            .to_string(),
                        model: payload
                            .get("model")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        input_json: payload
                            .get("input")
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "{}".to_string()),
                    })
                    .await?;
                json!({ "taskId": task.id, "status": task.status }).to_string()
            }
            _ => json!({ "approved": true }).to_string(),
        };

        repo::update_agent_proposal_status(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            proposal_id,
            "applied",
            &result_json,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("提案不存在"))
    }

    pub async fn reject_proposal(&self, proposal_id: &str) -> Result<AgentProposalRow, AppError> {
        let proposal = repo::get_agent_proposal(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            proposal_id,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("提案不存在"))?;

        if proposal.status != "pending" {
            return Err(AppError::conflict(format!(
                "提案当前状态为 {}，无法拒绝",
                proposal.status
            )));
        }

        repo::update_agent_proposal_status(
            self.ops.db().pool(),
            self.ops.workspace_id(),
            proposal_id,
            "rejected",
            r#"{"rejected":true}"#,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("提案不存在"))
    }
}

fn should_propose_canvas_node(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains("添加")
        || text.contains("新增")
        || text.contains("分镜")
        || text.contains("节点")
        || lower.contains("add node")
        || lower.contains("storyboard")
}

#[cfg(test)]
mod tests {
    use super::*;
    use beeftv_db::Database;

    #[tokio::test]
    async fn durable_session_budget_cursor_and_proposal_approval() {
        let db = Database::open_in_memory().await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();

        let canvas = repo::create_canvas_project(
            db.pool(),
            &ws.id,
            None,
            "第1集画布".into(),
            r#"{"nodes":[]}"#.into(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();

        let ops = WorkspaceOps::new(db.clone(), ws.id.clone(), None);
        let runtime = AgentRuntime::new(ops);

        let session = runtime
            .create_session("分镜共创".into(), canvas.id.clone(), "mock".into(), "".into(), 10)
            .await
            .unwrap();

        let turn = runtime
            .send_message(&session.id, "新增一个雨夜天台分镜节点".into())
            .await
            .unwrap();
        assert_eq!(turn.user_message.seq, 1);
        assert_eq!(turn.assistant_message.seq, 2);
        assert_eq!(turn.spent_budget_cents, 1);
        let proposal = turn.proposal.expect("should propose canvas node");
        assert_eq!(proposal.status, "pending");

        // 断线游标恢复：只拉取 seq > 1 的消息
        let resumed = runtime.list_messages_after(&session.id, 1).await.unwrap();
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].seq, 2);

        // 审批提案并验证画布 revision 递增且节点写入成功
        let applied = runtime.approve_proposal(&proposal.id).await.unwrap();
        assert_eq!(applied.status, "applied");

        let updated_canvas = repo::get_canvas_project(db.pool(), &ws.id, &canvas.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_canvas.revision, 2);
        let parsed: Value = serde_json::from_str(&updated_canvas.payload_json).unwrap();
        assert_eq!(parsed["nodes"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn multi_turn_tool_orchestration_with_skill_context() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let step = Arc::new(AtomicUsize::new(0));
        let seen_system = Arc::new(tokio::sync::Mutex::new(String::new()));
        let seen_tool_reply = Arc::new(tokio::sync::Mutex::new(false));
        let step_bg = Arc::clone(&step);
        let sys_bg = Arc::clone(&seen_system);
        let tool_bg = Arc::clone(&seen_tool_reply);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let st = Arc::clone(&step_bg);
                let sys_m = Arc::clone(&sys_bg);
                let tool_m = Arc::clone(&tool_bg);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let hdr_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 { return; }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..hdr_end]).to_string();
                    let cl: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < hdr_end + cl {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 { break; }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let req_body = String::from_utf8_lossy(&buf[hdr_end..hdr_end + cl.min(buf.len() - hdr_end)]).to_string();
                    let cur = st.fetch_add(1, Ordering::SeqCst);
                    let resp_json = if cur == 0 {
                        *sys_m.lock().await = req_body;
                        json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": null,
                                    "tool_calls": [
                                        {
                                            "id": "call-1",
                                            "type": "function",
                                            "function": { "name": "get_canvas_summary", "arguments": "{}" }
                                        },
                                        {
                                            "id": "call-2",
                                            "type": "function",
                                            "function": {
                                                "name": "propose_canvas_node_create",
                                                "arguments": "{\"label\":\"镜头1\",\"prompt\":\"冷色调雨夜街道\"}"
                                            }
                                        },
                                        {
                                            "id": "call-3",
                                            "type": "function",
                                            "function": {
                                                "name": "propose_generation_task",
                                                "arguments": "{\"taskType\":\"text\",\"provider\":\"mock\",\"prompt\":\"写开场旁白\"}"
                                            }
                                        }
                                    ]
                                }
                            }]
                        })
                    } else {
                        if req_body.contains("\"role\":\"tool\"") && req_body.contains("pending_approval") {
                            *tool_m.lock().await = true;
                        }
                        json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "已查看画布并按技能规则创建了 2 条待审批提案。"
                                }
                            }]
                        })
                    };
                    let body = resp_json.to_string();
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(raw.as_bytes()).await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("beeftv-agent-tools-{}", Uuid::new_v4()));
        let db = Database::open(&beeftv_db::DbConfig::from_data_dir(&dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let ws = repo::ensure_default_workspace(db.pool()).await.unwrap();
        let canvas = repo::create_canvas_project(
            db.pool(),
            &ws.id,
            None,
            "工具编排画布".into(),
            r#"{"nodes":[]}"#.into(),
            String::new(),
            String::new(),
        )
        .await
        .unwrap();
        let skill = repo::upsert_skill(
            db.pool(),
            &ws.id,
            repo::UpsertSkillInput {
                name: "悬疑冷调规则".into(),
                author_name: "team".into(),
                version_label: "1.0.0".into(),
                source_type: "local".into(),
                description: "雨夜冷光".into(),
                instruction: "所有分镜必须保持高反差冷蓝光影".into(),
                status: 1,
            },
        )
        .await
        .unwrap();
        repo::upsert_provider_setting(
            db.pool(),
            &ws.id,
            repo::UpsertProviderSettingInput {
                id: None,
                provider: "openai-mock".into(),
                name: "Mock OpenAI".into(),
                base_url: format!("http://{addr}/v1"),
                api_key_encrypted: None,
                secret_key_encrypted: None,
                default_model: "gpt-mock".into(),
                extra_json: "{}".into(),
                enabled: true,
            },
        )
        .await
        .unwrap();

        let ops = WorkspaceOps::new(db.clone(), ws.id.clone(), None);
        let runtime = AgentRuntime::new(ops);
        let session = runtime
            .create_session("编排测试".into(), canvas.id.clone(), "openai-mock".into(), "gpt-mock".into(), 50)
            .await
            .unwrap();
        runtime
            .set_pinned_skill_ids(&session.id, vec![skill.id.clone()])
            .await
            .unwrap();

        let reply = runtime
            .send_message(&session.id, "帮我先看画布再规划镜头1和旁白任务".into())
            .await
            .unwrap();
        assert!(seen_system.lock().await.contains("高反差冷蓝光影"));
        assert!(*seen_tool_reply.lock().await);
        assert_eq!(reply.active_skills, vec!["悬疑冷调规则".to_string()]);
        assert_eq!(reply.proposals.len(), 2);

        for p in &reply.proposals {
            let applied = runtime.approve_proposal(&p.id).await.unwrap();
            assert_eq!(applied.status, "applied");
        }
        let updated_canvas = repo::get_canvas_project(db.pool(), &ws.id, &canvas.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_canvas.revision, 2);
        let tasks = repo::list_tasks(db.pool(), &ws.id, None, false, 10).await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].prompt, "写开场旁白");

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
