//! 用户和团队共用同一个 Durable 调度器，模型访问与工具权限由服务端宿主提供。
use super::*;
use beeftv_providers::client::{ChatCompletionResponse, ChatToolCall};

pub trait TurnHost: Send {
    // Let a host atomically seal the active request, or include a concurrent supplement.
    fn accept_reply(&mut self) -> impl Future<Output = Result<bool, AppError>> + Send {
        std::future::ready(Ok(true))
    }
    fn request(
        &mut self,
        step: usize,
        messages: &[Value],
    ) -> impl Future<Output = Result<Option<ChatCompletionResponse>, AppError>> + Send;
    fn dispatch(
        &mut self,
        step: usize,
        call: ChatToolCall,
    ) -> impl Future<Output = Result<Value, AppError>> + Send;
}

pub enum TurnOutcome {
    Waiting,
    Done(String, usize),
    Limit(usize),
}

pub async fn run_turn(
    host: &mut impl TurnHost,
    mut messages: Vec<Value>,
) -> Result<TurnOutcome, AppError> {
    for step in 0..MAX_TOOL_STEPS {
        let Some(response) = host.request(step, &messages).await? else {
            return Ok(TurnOutcome::Waiting);
        };
        if response.tool_calls.is_empty() {
            if host.accept_reply().await? {
                return Ok(TurnOutcome::Done(response.content, step + 1));
            }
            continue;
        }
        let calls: Vec<_> = response
            .tool_calls
            .iter()
            .map(|call| {
                json!({"id":call.id,"type":"function",
            "function":{"name":call.name,"arguments":call.arguments.to_string()}})
            })
            .collect();
        messages.push(json!({"role":"assistant","tool_calls":calls,
            "content":if response.content.is_empty(){Value::Null}else{Value::String(response.content)}}));
        for call in response.tool_calls {
            let id = call.id.clone();
            let result = host.dispatch(step, call).await?;
            messages.push(json!({"role":"tool","tool_call_id":id,"content":result.to_string()}));
        }
    }
    Ok(TurnOutcome::Limit(MAX_TOOL_STEPS))
}

pub(super) struct PersonalHost<'a> {
    pub runtime: &'a AgentRuntime,
    pub session: &'a AgentSessionRow,
    pub client: SafeHttpClient,
    pub base_url: &'a str,
    pub key: &'a str,
    pub model: &'a str,
    pub proposals: Vec<AgentProposalRow>,
}

impl TurnHost for PersonalHost<'_> {
    async fn request(
        &mut self,
        _step: usize,
        messages: &[Value],
    ) -> Result<Option<ChatCompletionResponse>, AppError> {
        chat_completions_with_tools(
            &self.client,
            self.base_url,
            self.key,
            self.model,
            messages,
            &tools::tool_definitions(),
            Some(0.7),
        )
        .await
        .map(Some)
        .map_err(|e| AppError::new(502, format!("上游模型调用失败: {e}")))
    }

    async fn dispatch(&mut self, _step: usize, tc: ChatToolCall) -> Result<Value, AppError> {
        let session = self.session;
        self.runtime
            .emit(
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
                        self.runtime.ops.db().pool(),
                        self.runtime.ops.workspace_id(),
                        &session.id,
                        canvas_id,
                        action_type,
                        summary,
                        patch.to_string(),
                    )
                    .await
                    .map_err(AppError::internal)?;
                    let pid = proposal.id.clone();
                    self.proposals.push(proposal);
                    json!({ "status": "pending_approval", "proposalId": pid })
                }
                Err(err) => json!({ "error": err }),
            }
        } else {
            match tools::execute_read_tool(
                &self.runtime.ops,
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

        self.runtime
            .emit(
                &session.id,
                session.last_seq,
                "tool_result",
                json!({ "id": tc.id, "name": tc.name, "result": tool_result_val }),
            )
            .await;

        Ok(tool_result_val)
    }
}
