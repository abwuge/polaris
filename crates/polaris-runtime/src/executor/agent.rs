//! One autonomous agent session per assignment. Tools enter Polaris through
//! the same typed, role-specific dispatch and operation ledger as native calls.
//! A receipt is sent only after the executor checkpoint has recorded the result.
use super::*;
use crate::llm::{FunctionCall, StreamEvent};
use polaris_plugin_sdk::agent::{AgentAssignment, AgentEvent, AgentInput, AgentSession};
use std::collections::{HashSet, VecDeque};

type AgentResult<T> = std::result::Result<T, LlmError>;

pub(super) struct Assignment {
    session: Box<dyn AgentSession>,
    queued: VecDeque<AgentEvent>,
    seen: HashSet<String>,
    pub(super) failed: bool,
}

fn provider(error: anyhow::Error) -> LlmError {
    LlmError::Provider(error.to_string())
}

impl Assignment {
    async fn next(&mut self) -> AgentResult<AgentEvent> {
        while self.queued.is_empty() {
            self.queued
                .extend(self.session.poll().await.map_err(provider)?);
        }
        let event = self.queued.pop_front().expect("polled at least one event");
        match event {
            AgentEvent::Failed(error) => Err(LlmError::Provider(error)),
            AgentEvent::Tool(ref call)
                if call.call_id.trim().is_empty() || !self.seen.insert(call.call_id.clone()) =>
            {
                Err(LlmError::Provider(
                    "代理工具请求 ID 缺失或重复，已停止以避免重复操作".into(),
                ))
            }
            AgentEvent::Finished { .. } if !self.queued.is_empty() => {
                Err(LlmError::Provider("代理结束后仍有未确认的事件".into()))
            }
            event => Ok(event),
        }
    }

    async fn input(&self, input: AgentInput) -> AgentResult<()> {
        self.session.input(input).await.map_err(provider)
    }

    /// Release an MCP request before waiting on a long-lived child. A later
    /// message brings back the actual report, or steers the waiting parent.
    /// Terminal submissions also finish their current prompt so the provider
    /// can account for usage. Neither acknowledgement asserts acceptance.
    pub(super) async fn acknowledge_boundary(
        &mut self,
        call: &FunctionCall,
    ) -> AgentResult<Option<TokenUsage>> {
        let content = match call.name.as_str() {
            "delegate" | "conversation_await_task" => "Request queued. Stop now. The host will send the outcome or a new instruction as a follow-up message. Do not poll or assume success.",
            "done" | "deliver" | "blocked" | "handoff" => "Submission received for validation. End this turn now without further actions. Do not repeat your submission.",
            _ => return Ok(None),
        };
        self.input(AgentInput::ToolResult {
            call_id: call.call_id.clone(),
            content: content.into(),
            is_error: false,
        })
        .await?;
        loop {
            match self.next().await? {
                AgentEvent::Finished { usage } => return Ok(Some(usage.unwrap_or_default())),
                AgentEvent::Text(_) => {}
                AgentEvent::Tool(call) => {
                    self.input(AgentInput::ToolResult {
                        call_id: call.call_id,
                        content:
                            "This turn is closed. No action ran. Stop and await the next message."
                                .into(),
                        is_error: true,
                    })
                    .await?;
                }
                AgentEvent::Failed(_) => unreachable!(),
            }
        }
    }

    async fn action(&mut self, preview: &mut stream::Preview) -> AgentResult<DecisionInput> {
        let mut text = String::new();
        loop {
            match self.next().await? {
                AgentEvent::Text(chunk) => {
                    text.push_str(&chunk);
                    preview.event(StreamEvent::Text(chunk));
                }
                AgentEvent::Tool(call) => {
                    preview.event(StreamEvent::ToolDone(call.clone()));
                    return Ok(DecisionInput {
                        text,
                        tool_calls: vec![call],
                        usage: TokenUsage::default(),
                    });
                }
                AgentEvent::Finished { usage } => {
                    if text.trim().is_empty() {
                        return Err(LlmError::Incomplete { usage });
                    }
                    return Ok(DecisionInput {
                        text,
                        tool_calls: vec![],
                        usage: usage.unwrap_or_default(),
                    });
                }
                AgentEvent::Failed(_) => unreachable!(),
            }
        }
    }
}

impl Executor {
    pub(super) async fn next_agent_event(
        &mut self,
        frame: crate::acquisition::Frame,
        lookup: Option<MemoryLookup>,
        batch: InputBatch,
        continuing: bool,
    ) -> AgentResult<DecisionInput> {
        if let Some(remaining) = self.task_tokens_left {
            return Err(LlmError::TaskBudget {
                remaining,
                input: None,
                output: 0,
                embedding_tokens: 0,
            });
        }
        let mut preview = self.start_preview().await;
        REQUESTED_MEMORY
            .scope(lookup, async {
                crate::acquisition::FRAME
                    .scope(frame, self.transfer_assignment_input(batch, continuing))
                    .await?;
                self.assignment
                    .as_mut()
                    .expect("assignment opened")
                    .action(&mut preview)
                    .await
            })
            .await
    }

    async fn transfer_assignment_input(
        &mut self,
        batch: InputBatch,
        continuing: bool,
    ) -> AgentResult<()> {
        let mut images = Vec::new();
        let mut text = String::new();
        for message in batch.messages {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&message.content);
            images.extend(message.images);
        }
        if let Some(active) = &mut self.assignment {
            if let Some(output) = batch.output {
                let call_id = output["call_id"].as_str().unwrap_or_default().to_owned();
                let mut content = output["output"].as_str().unwrap_or_default().to_owned();
                if !text.is_empty() {
                    content.push_str("\n\nCurrent Polaris context:\n");
                    content.push_str(&text);
                }
                let is_error = std::mem::take(&mut active.failed);
                active
                    .input(AgentInput::ToolResult {
                        call_id,
                        content,
                        is_error,
                    })
                    .await?;
                if !images.is_empty() {
                    active
                        .input(AgentInput::Message {
                            text: "Additional images".into(),
                            images,
                        })
                        .await?;
                }
            } else if !text.is_empty() || !images.is_empty() {
                active.input(AgentInput::Message { text, images }).await?;
            }
            return Ok(());
        }

        // A resumed role gets a fresh, authorized session. Never send the old
        // session's tool call IDs, or use a recorded tool request as a command.
        if continuing {
            let history = self.recovery_context().await?;
            text = format!("{history}\n\n{text}");
        }
        if let Some(output) = batch.output {
            text.push_str("\n\nLast tool observation from the previous session:\n");
            text.push_str(output["output"].as_str().unwrap_or_default());
        }
        let instructions = format!("{}\n\n{}", self.system, include_str!("agent.md"));
        let assignment = AgentAssignment {
            model: self.model.clone(),
            instructions,
            goal: text,
            images,
            // The role can receive addressed instructions while waiting for
            // children. The host also checks the current phase on every call.
            tools: self.functions(true),
        };
        let client = self.client.agent().expect("agent binding");
        let session = client.start(assignment).await.map_err(provider)?;
        self.assignment = Some(Assignment {
            session,
            queued: VecDeque::new(),
            seen: HashSet::new(),
            failed: false,
        });
        Ok(())
    }

    async fn recovery_context(&self) -> AgentResult<String> {
        let mut text = format!(
            "Previous role context in Polaris. Original goal: {}\nCriteria: {}\nUse past work as evidence. Check the current state before retrying any action.",
            self.state.goal_text, self.state.dod.join("\n")
        );
        if let Some((store, task, agent)) = &self.durable {
            let records = store
                .retry_context(*task, *agent)
                .await
                .map_err(|e| LlmError::Provider(e.to_string()))?;
            text.push('\n');
            text.push_str(&records.continuation().to_string());
        }
        if let Some((_, current)) = &self.state.active_assignment {
            text.push_str("\nCurrent assignment:\n");
            text.push_str(current);
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests;
