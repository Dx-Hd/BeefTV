//! The UI, script receipts and confirmed production all use the same Durable step loop.
use super::*;
use beeftv_agent::{
    ResolvedTextModel,
    attachments::{self, Prepared},
    durable::{self, TurnHost, TurnOutcome},
};
use beeftv_core::password::sha256_hex;
use beeftv_ops::catalog;
use beeftv_providers::client::{ChatCompletionResponse, ChatToolCall, SafeHttpClient};
use tokio::sync::{mpsc, watch};

fn cancelled() -> AppError {
    AppError::conflict("已停止对话").with_reason(ErrorReason::Custom("turn_interrupted".into()))
}
fn internal(e: DbError) -> AppError {
    ApiError::from(e).0
}

fn descriptor_name(id: &str) -> String {
    id.replace('.', "_")
}
fn definition(t: &Turn) -> Vec<Value> {
    let mut tools:Vec<Value>=catalog::catalog(t.permission_mode=="read-only",Some(&t.permission_mode))
      .into_iter().filter(|v|!matches!(text(v,"id"),"canvas.generation.submit"|"canvas.generation.regenerate"|"skill.publish"))
      .map(|d|json!({"type":"function","function":{"name":descriptor_name(text(&d,"id")),"description":d["summary"],"parameters":d["params"]}})).collect();
    tools.push(json!({"type":"function","function":{"name":"update_plan","description":"记录或更新当前会话的真实制作计划和进度",
        "parameters":{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{
        "id":{"type":"string"},"title":{"type":"string"},"note":{"type":"string"},
        "status":{"type":"string","enum":["todo","doing","done","blocked","needs_user"]}},"required":["id","title","status"]}}},"required":["items"]}}}));
    tools
}

async fn messages(s: &AppState, t: &Turn, input: &Value) -> Result<Vec<Value>> {
    let ops = s.agent.workspace_ops();
    let summary = ops.get_canvas_summary(&t.canvas_id).await?;
    let canvas = ops.get_canvas_raw_json(&t.canvas_id).await?;
    let doc: Value = serde_json::from_str(&canvas.payload_json).map_err(AppError::internal)?;
    let chosen: Vec<String> =
        serde_json::from_value(input["selectedNodeIds"].clone()).map_err(AppError::internal)?;
    let mut system = beeftv_agent::canvas_context(Some(&summary), Some(&doc), &chosen);
    attachments::validate_message(&system)?;
    system.push_str(&format!("\n当前画布 ID 为 {}，版本 {}。只能在明确授权范围内调用工具。操作结果以回执为准。付费生成必须通过 canvas_generation_propose 等待用户批准，不能自行执行或假称完成。需要跟踪进度时调用 update_plan。",t.canvas_id,canvas.revision));
    let (after, plan) = turns::context(s.db.pool(), &t.user_id, &t.session_id).await?;
    if !plan.is_null() {
        system.push_str(&format!("\n上次保存的计划为 {plan}"))
    }
    let rows =
        beeftv_db::repo::list_agent_messages_after(s.db.pool(), &t.session_id, after).await?;
    let mut messages = vec![json!({"role":"system","content":system})];
    let prior: Vec<_> = rows
        .iter()
        .filter(|m| {
            m.seq < t.seq
                && !m.content.is_empty()
                && matches!(m.role.as_str(), "user" | "assistant")
        })
        .rev()
        .take(20)
        .collect();
    for m in prior.iter().rev() {
        if attachments::validate_message(&m.content).is_ok() {
            messages.push(json!({"role":m.role,"content":m.content}));
        }
    }
    messages.push(json!({"role":"user","content":input["message"]}));
    Ok(messages)
}

struct Host<'a> {
    s: &'a AppState,
    t: Turn,
    tools: Vec<Value>,
    tx: &'a mpsc::Sender<String>,
    cancel: watch::Receiver<bool>,
    data: &'a mut Value,
    model: ResolvedTextModel,
    policy: attachments::privacy::Policy,
    client: SafeHttpClient,
    prepared: Prepared,
    instruction: String,
    supplements: Vec<String>,
}

impl Host<'_> {
    async fn current(&self) -> std::result::Result<(), AppError> {
        if *self.cancel.borrow() {
            return Err(cancelled());
        }
        if self.model.channel_id == "beeftv" {
            let current = beeftv_agent::resolve_text_model(self.s.db.data_dir())
                .await
                .map_err(|_| AppError::conflict("个人算力连接已改变"))?;
            if current.channel_id != self.model.channel_id
                || current.model != self.model.model
                || current.base_url != self.model.base_url
                || current.api_key != self.model.api_key
                || current.protocol != self.model.protocol
            {
                return Err(AppError::conflict("原助手模型或连接已改变，请重新确认"));
            }
        }
        if !self.t.continuation_id.is_empty() {
            follow::verify(
                self.s.db.pool(),
                &self.t.user_id,
                &self.t.continuation_id,
                &self.t.id,
                &self.t.session_id,
            )
            .await
            .map_err(|_| cancelled())?;
        }
        Ok(())
    }
    async fn updated(&mut self) -> Result<()> {
        let s = self.s;
        let t = turns::get(s.db.pool(), &self.t.user_id, &self.t.id).await?;
        if t.status != "running" {
            return Err(cancelled().into());
        }
        if t.steer_seq != self.t.steer_seq {
            let body = t.input()?;
            for extra in array(&body["supplementInputs"])
                .iter()
                .skip(self.supplements.len())
            {
                let added = attachments::prepare(
                    s.agent.workspace_ops(),
                    &t.canvas_id,
                    array(&extra["attachments"]),
                    array(&extra["references"]),
                )
                .await?;
                self.prepared.extend(added)?;
                self.supplements.push(text(extra, "message").to_owned());
            }
            self.instruction = skill_context::supplement(
                &s.db,
                &t.user_id,
                &t.canvas_id,
                &t.session_id,
                &t.id,
                &[],
            )
            .await?
            .instruction;
            self.t = t;
        }
        Ok(())
    }
    async fn plan(&mut self, args: &Value) -> Result<Value> {
        let items = args["items"]
            .as_array()
            .ok_or_else(|| invalid("请提供计划步骤"))?;
        let mut ids = std::collections::HashSet::new();
        if items.len() > 64
            || items.iter().any(|v| {
                text(v, "title").is_empty()
                    || text(v, "id").is_empty()
                    || !ids.insert(text(v, "id"))
                    || !matches!(
                        text(v, "status"),
                        "todo" | "doing" | "done" | "needs_user" | "blocked"
                    )
            })
        {
            return Err(invalid("计划步骤和状态无效"));
        }
        let plan = json!({"items":items,"updatedAt":chrono::Utc::now().to_rfc3339()});
        if plan.to_string().len() > 32768 {
            return Err(invalid("制作计划过长"));
        }
        turns::update_plan(self.s.db.pool(), &self.t, &plan).await?;
        self.data["plan"] = plan.clone();
        chat::emit(self.tx, json!({"type":"plan","plan":plan}));
        Ok(plan)
    }
    async fn operation(&mut self, call: &ChatToolCall) -> Result<Value> {
        let mut args = call.arguments.clone();
        if !args.is_object() {
            return Err(invalid("工具参数无效"));
        }
        if call.name == "update_plan" {
            return self.plan(&args).await;
        }
        let op = catalog::descriptors()
            .iter()
            .find(|item| descriptor_name(text(item, "id")) == call.name)
            .map(|item| text(item, "id"))
            .ok_or_else(|| invalid("未登记的工具"))?;
        let d = catalog::descriptor(op).ok_or_else(|| invalid("操作不存在"))?;
        if d["params"]["properties"].get("canvasId").is_some() {
            if args.get("canvasId").is_some_and(|v| v != &self.t.canvas_id) {
                return Err(AppError::forbidden("请在本轮画布内操作").into());
            }
            args["canvasId"] = json!(self.t.canvas_id);
        }
        if op == "skill.script.run" {
            if self.t.permission_mode == "read-only" {
                return Err(AppError::forbidden("只读轮次不能运行脚本").into());
            }
            return Ok(
                skill_context::propose(&self.s.db, &self.t.user_id, &self.t.id, &args).await?,
            );
        }
        let op_id = format!(
            "assistant:{}",
            sha256_hex(&format!("{}:{}", self.t.id, call.id))
        );
        let result = routes_operations::execute_assistant(
            self.s,
            &self.t.id,
            &self.t.canvas_id,
            op,
            &op_id,
            args.clone(),
        )
        .await?;
        let data = &result["result"];
        if d["readOnly"] == false && (data["revision"].is_i64() || result["revision"].is_i64()) {
            let revision = data["revision"]
                .as_i64()
                .or_else(|| result["revision"].as_i64())
                .unwrap_or_default();
            let before = args["expectedRevision"].as_i64().unwrap_or(revision - 1);
            if self.data["change"].is_null() {
                self.data["change"] = json!({"revisionBefore":before,"createdNodeIds":[],"updatedNodeIds":[],"createdEdgeIds":[],"deletedNodeIds":[],"deletedEdgeIds":[]})
            }
            let change = &mut self.data["change"];
            change["revisionAfter"] = json!(revision);
            if op == "canvas.timeline.update" {
                change["timelineUpdated"] = json!(true)
            }
            if op == "canvas.document.commit" {
                change["documentUpdated"] = json!(true)
            }
            for field in [
                "createdNodeIds",
                "updatedNodeIds",
                "createdEdgeIds",
                "deletedEdgeIds",
                "deletedNodeIds",
            ] {
                for v in array(&data[field]) {
                    push_unique(&mut change[field], v)
                }
            }
            if op == "canvas.nodes.create" {
                for v in array(&data["created"]) {
                    push_unique(&mut change["createdNodeIds"], &v["id"])
                }
            }
            if op.starts_with("canvas.node.") {
                push_unique(
                    &mut change[if op == "canvas.node.delete" {
                        "deletedNodeIds"
                    } else {
                        "updatedNodeIds"
                    }],
                    &args["nodeId"],
                )
            }
            if op == "canvas.edge.create" {
                push_unique(&mut change["createdEdgeIds"], &data["edgeId"])
            }
            if op == "canvas.edge.delete" {
                push_unique(&mut change["deletedEdgeIds"], &args["edgeId"])
            }
        }
        Ok(data.clone())
    }
}
fn push_unique(list: &mut Value, id: &Value) {
    if let Some(v) = list.as_array_mut()
        && id.is_string()
        && !v.contains(id)
    {
        v.push(id.clone())
    }
}

impl TurnHost for Host<'_> {
    async fn accept_reply(&mut self) -> std::result::Result<bool, AppError> {
        self.current().await?;
        turns::seal(self.s.db.pool(), &self.t)
            .await
            .map_err(internal)
    }
    async fn request(
        &mut self,
        step: usize,
        messages: &[Value],
    ) -> std::result::Result<Option<ChatCompletionResponse>, AppError> {
        self.current().await?;
        self.updated().await.map_err(|e| e.0)?;
        let mut prepared = messages.to_vec();
        if let Some(text) = prepared[0]["content"].as_str() {
            prepared[0]["content"] = json!(format!("{text}\n{}", self.instruction))
        }
        if !self.supplements.is_empty()
            && let Some(user) = prepared.iter_mut().rfind(|m| m["role"] == "user")
        {
            let text = user["content"].as_str().unwrap_or_default();
            user["content"] = json!(format!(
                "{text}\n用户补充：\n{}",
                self.supplements.join("\n")
            ));
        }
        self.prepared.apply(&mut prepared)?;
        beeftv_providers::client::check_assistant_inputs(self.model.protocol, &prepared).map_err(
            |e| {
                AppError::bad_request(e.message())
                    .with_reason(ErrorReason::Custom(e.reason().to_owned()))
            },
        )?;
        if step > 0 {
            chat::emit(self.tx, json!({"type":"text_snapshot","text":""}));
        }
        let tx = self.tx;
        let mut snapshot = String::new();
        let mut last = std::time::Instant::now();
        let pool = self.s.db.pool();
        let t = &self.t;
        let data = &*self.data;
        let fut = self.policy.stream_protocol(
            self.model.protocol,
            &self.client,
            &self.model.base_url,
            &self.model.api_key,
            &self.model.model,
            &prepared,
            &self.tools,
            |delta| {
                snapshot.push_str(&delta);
                chat::emit(tx, json!({"type":"text_delta","delta":delta}));
                let checkpoint = if last.elapsed().as_millis() >= 400 {
                    last = std::time::Instant::now();
                    let mut v = data.clone();
                    v["streamed"] = json!(snapshot);
                    Some(v)
                } else {
                    None
                };
                async move {
                    if let Some(v) = checkpoint {
                        turns::progress(pool, t, &v).await.map_err(|_| {
                            beeftv_providers::client::ProviderClientError::Cancelled
                        })?;
                    }
                    Ok(())
                }
            },
        );
        let response = tokio::select! {
            biased;
            _=self.cancel.changed()=>return Err(cancelled()),
            r=fut=>r.map_err(|e|{
                let (msg,reason)=beeftv_agent::sanitize_provider_error(&e);
                AppError::new(422,msg).with_reason(ErrorReason::Custom(reason.into()))
            })?,
        };
        self.current().await?;
        Ok(Some(response))
    }
    async fn dispatch(
        &mut self,
        _step: usize,
        call: ChatToolCall,
    ) -> std::result::Result<Value, AppError> {
        self.current().await?;
        if !self
            .tools
            .iter()
            .any(|tool| tool["function"]["name"] == call.name)
        {
            return Err(AppError::forbidden("该轮无权调用此工具"));
        }
        if call.id.len() > 192 || call.arguments.to_string().len() > (512 << 10) {
            return Err(AppError::bad_request("工具参数过长"));
        }
        let mut event = json!({"tool":call.name,"toolCallId":call.id,"isError":false});
        let result = match self.operation(&call).await {
            Ok(mut value) => {
                if matches!(call.name.as_str(), "media_inspect" | "media_overview") {
                    self.prepared.absorb_tool(&call.name, &mut value)?;
                }
                self.policy.cleaned(&value)
            }
            Err(e) => {
                event["isError"] = json!(true);
                let msg = self.policy.cleaned(&json!(e.0.public_message()));
                event["error"] = msg.clone();
                json!({"error":msg,"reason":e.0.reason})
            }
        };
        self.data["toolCalls"]
            .as_array_mut()
            .unwrap()
            .push(event.clone());
        chat::emit(self.tx, json!({"type":"tool_call","toolCall":event}));
        turns::progress(self.s.db.pool(), &self.t, self.data)
            .await
            .map_err(internal)?;
        if result.to_string().len() > 512 * 1024 {
            return Ok(json!({"message":"结果已保存，请缩小查询范围"}));
        }
        Ok(result)
    }
}

pub(super) async fn perform(
    s: &AppState,
    t: &Turn,
    prepared: Prepared,
    policy: attachments::privacy::Policy,
    tx: &mpsc::Sender<String>,
    cancel: watch::Receiver<bool>,
    data: &mut Value,
) -> Result<()> {
    let input = t.input()?;
    let binding = skill_context::bind(
        &s.db,
        &t.user_id,
        &t.canvas_id,
        &t.session_id,
        &t.id,
        array(&input["skills"]),
    )
    .await?;
    let model = beeftv_agent::resolve_text_model(s.db.data_dir())
        .await
        .map_err(|e| {
            AppError::bad_request(e.message()).with_reason(ErrorReason::Custom(e.reason().into()))
        })?;
    let client = SafeHttpClient::from_env()
        .and_then(|c| c.for_origin(&model.base_url))
        .map_err(|_| invalid("模型服务地址无效"))?;
    let history = messages(s, t, &input).await?;
    let mut host = Host {
        s,
        policy,
        t: t.clone(),
        tx,
        cancel,
        data,
        model,
        client,
        tools: definition(t),
        prepared,
        instruction: binding.instruction,
        supplements: vec![],
    };
    let outcome = durable::run_turn(&mut host, history).await?;
    match outcome {
        TurnOutcome::Done(reply, _) => {
            host.current().await?;
            host.policy.checked(&reply)?;
            host.data["reply"] = json!(reply);
            Ok(())
        }
        _ => Err(conflict(
            "tool_step_limit",
            "本轮工具步骤达到上限，请核对已完成的操作",
        )),
    }
}
