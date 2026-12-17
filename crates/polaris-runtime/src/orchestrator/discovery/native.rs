//! A native scout uses the same durable wire history as an ordinary role.
//! No private guidance, goal or memory may enter the shared prefix.
use super::*;
use crate::llm::{
    durable::{self, DurableTransport},
    retry, LlmResponse, Message, Role,
};
use crate::roles::{message_request, parse_response};
use serde_json::json;
use uuid::Uuid;

fn user(content: String) -> Message {
    Message {
        role: Role::User,
        content,
        images: Vec::new(),
    }
}

/// JSON backends don't implement native function calls. The ID is local to
/// validation and bookkeeping; only the actual messages enter their history.
fn action(
    mut response: LlmResponse,
    native: bool,
) -> std::result::Result<Option<FunctionCall>, RoleError> {
    match (native, response.tool_calls.len()) {
        (true, 1) => Ok(response.tool_calls.pop()),
        (true, 0) if response.text.trim() == "READY" => Ok(None),
        (false, 0) => {
            let (mut args, _) = parse_response::<Value>(response)?;
            let step = args
                .as_object_mut()
                .and_then(|fields| fields.remove("step"));
            match step.as_ref().and_then(Value::as_str) {
                Some("ready") if args == json!({}) => Ok(None),
                Some(name @ ("read" | "inspect")) => Ok(Some(FunctionCall {
                    name: name.to_owned(),
                    arguments: args.to_string(),
                    call_id: Uuid::new_v4().to_string(),
                })),
                _ => Err(RoleError::new("共同调查需要一个读取操作或明确结束")),
            }
        }
        _ => Err(RoleError::new("共同调查调用未正确完成")),
    }
}

impl RunContext {
    pub(super) async fn gather_native(
        &self,
        node: &AgentNode,
        binding: &RoleClient,
        scout: &mut Executor,
        question: &str,
    ) -> Result<Option<Seed>> {
        let seed = SharedWindow::new(node.id);
        let client = binding
            .client
            .execution_session()
            .unwrap_or_else(|| binding.client.clone());
        let native = client.supports_native_tools();
        let transport = DurableTransport::new(
            client,
            self.runner.store.clone(),
            self.task,
            node.id,
            self.allowance.clone(),
            scout.model_limits.and_then(|limits| limits.output),
        );
        let assignment = scout.discovery_request(question);
        let mut request = message_request(
            scout.model(),
            &assignment.instructions,
            Some(seed.cache_key()),
            vec![user(assignment.goal)],
        );
        if native {
            request.tools = assignment.tools.clone();
        }
        let mut queries = Queries::default();
        self.role_event(
            node,
            scout.model(),
            RoleStatus::Running,
            "正在收集并行任务的共同材料".into(),
            TokenUsage::default(),
        )
        .await?;
        loop {
            self.check_budget().await?;
            self.check_request_admission()?;
            let (response, mut usage, _) = durable::complete_window(
                &self.runner.config.context,
                scout.model_limits,
                Uuid::new_v4(),
                retry::retry(
                    self.runner.store.tuning(),
                    Some((self.task, node.id)),
                    || transport.complete(request.clone()),
                ),
            )
            .await;
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    let error = RoleError::from_model(error, usage);
                    self.charge(error.usage, 0).await?;
                    self.role_event(
                        node,
                        scout.model(),
                        RoleStatus::Failed,
                        "共同调查中断".into(),
                        error.usage,
                    )
                    .await?;
                    return Err(error.into());
                }
            };
            usage.add(response.usage);
            let next = action(response, native);
            self.charge(usage, u64::from(matches!(&next, Ok(None))))
                .await?;
            let (ready, status, summary) = match &next {
                Ok(None) => {
                    let (ready, label) = queries.outcome(true);
                    (ready, RoleStatus::Completed, label)
                }
                _ => (false, RoleStatus::Running, "共同调查".into()),
            };
            self.role_event(node, scout.model(), status, summary, usage)
                .await?;
            let Some(call) = next? else {
                return Ok(ready.then_some(Seed::Native(seed)));
            };
            let reply = self
                .observe_shared(node, scout, &mut queries, call, &assignment.tools)
                .await?;
            let AgentInput::ToolResult {
                call_id, content, ..
            } = reply
            else {
                return Err(RoleError::new("共同调查缺少工具结果").into());
            };
            request.messages.clear();
            if native {
                request.context_items = vec![json!({
                    "type":"function_call_output", "call_id":call_id, "output":content
                })];
            } else {
                request.messages.push(user(content));
            }
        }
    }
}
