//! One autonomous agent session per assignment. Tools enter Polaris through
//! the same typed, role-specific dispatch and operation ledger as native calls.
//! A receipt is sent only after the executor checkpoint has recorded the result.
use super::*;
use crate::llm::{FunctionCall, StreamEvent};
use polaris_plugin_sdk::agent::{
    is_session_closed_error, AgentAssignment, AgentCapabilities, AgentEvent, AgentInput,
    AgentSession, TOOL_CALLBACK_EXPIRED,
};
use polaris_plugin_sdk::llm::TransientKind;
use std::collections::{HashSet, VecDeque};

type AgentResult<T> = std::result::Result<T, LlmError>;

pub(super) struct Assignment {
    session: Box<dyn AgentSession>,
    capabilities: AgentCapabilities,
    pub(super) session_key: String,
    queued: VecDeque<AgentEvent>,
    seen: HashSet<String>,
    pub(super) failed: bool,
    turn_active: bool,
}

fn provider(error: anyhow::Error) -> LlmError {
    crate::llm::agent_evidence::provider_error(error)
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
            AgentEvent::Transient {
                kind,
                message,
                retry_after,
            } => Err(LlmError::transient_with_retry(
                kind,
                retry_after,
                Some(message),
            )),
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

    async fn input(&mut self, input: AgentInput) -> AgentResult<()> {
        self.send(input, false).await
    }

    async fn send(&mut self, input: AgentInput, terminal_ack: bool) -> AgentResult<()> {
        match self.session.input(input).await {
            Ok(()) => Ok(()),
            Err(err) if terminal_ack && err.to_string() == TOOL_CALLBACK_EXPIRED => {
                // Only this receipt was lost. Preserve a failure already delivered
                // in the same batch, even if its text matches the SDK marker.
                if let Some(reason) = self.queued.iter().find_map(|event| match event {
                    AgentEvent::Failed(reason) => Some(reason),
                    _ => None,
                }) {
                    return Err(LlmError::Provider(reason.clone()));
                }
                // The boundary handler drops the stale session and continues
                // validation without asking the agent to repeat its submission.
                Err(LlmError::transient_detail(
                    TransientKind::InterruptedStream,
                    TOOL_CALLBACK_EXPIRED,
                ))
            }
            Err(err) => {
                let error = provider(err);
                // If the remote agent process exited due to a network error
                // while the host was executing a tool or between turns, drain
                // queued events so the real Transient/Failed cause is surfaced
                // instead of a generic "session closed" error.
                if self.capabilities.drain_events_on_session_close
                    && matches!(&error, LlmError::Provider(msg) if is_session_closed_error(msg))
                {
                    for event in self.queued.drain(..) {
                        match event {
                            AgentEvent::Transient {
                                kind,
                                message,
                                retry_after,
                            } => {
                                return Err(LlmError::transient_with_retry(
                                    kind,
                                    retry_after,
                                    Some(message),
                                ));
                            }
                            AgentEvent::Failed(reason) => {
                                return Err(LlmError::Provider(reason));
                            }
                            _ => {}
                        }
                    }
                    if let Ok(events) = self.session.poll().await {
                        for event in events {
                            match event {
                                AgentEvent::Transient {
                                    kind,
                                    message,
                                    retry_after,
                                } => {
                                    return Err(LlmError::transient_with_retry(
                                        kind,
                                        retry_after,
                                        Some(message),
                                    ));
                                }
                                AgentEvent::Failed(reason) => {
                                    return Err(LlmError::Provider(reason));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Err(error)
            }
        }
    }

    /// Release an MCP request before waiting on a long-lived child. A later
    /// message brings back the actual report, or steers the waiting parent.
    /// Terminal submissions also finish their current prompt so the provider
    /// can account for usage. Neither acknowledgement asserts acceptance.
    pub(super) async fn acknowledge_boundary(
        &mut self,
        call: &FunctionCall,
    ) -> AgentResult<Option<TokenUsage>> {
        let (content, terminal) = match call.name.as_str() {
            "delegate" | "conversation_await_task" => ("Request queued. Stop now. The host will send the outcome or a new instruction as a follow-up message. Do not poll or assume success.", false),
            "done" | "deliver" | "blocked" | "handoff" => ("Submission received for validation. End this turn now without further actions. Do not repeat your submission.", true),
            _ => return Ok(None),
        };
        self.send(
            AgentInput::ToolResult {
                call_id: call.call_id.clone(),
                content: content.into(),
                images: Vec::new(),
                is_error: false,
            },
            terminal,
        )
        .await?;
        loop {
            match self.next().await? {
                AgentEvent::Finished { usage } => {
                    self.turn_active = false;
                    return Ok(Some(usage.unwrap_or_default()));
                }
                AgentEvent::Text(_) | AgentEvent::Progress => {}
                AgentEvent::Tool(call) => {
                    self.input(AgentInput::ToolResult {
                        call_id: call.call_id,
                        content:
                            "This turn is closed. No action ran. Stop and await the next message."
                                .into(),
                        images: Vec::new(),
                        is_error: true,
                    })
                    .await?;
                }
                AgentEvent::Failed(_) | AgentEvent::Transient { .. } => unreachable!(),
            }
        }
    }

    async fn action(&mut self, preview: &mut stream::Preview) -> AgentResult<DecisionInput> {
        if !self.turn_active {
            return Err(LlmError::Provider(
                "代理会话当前没有活跃请求，无法继续等待事件".into(),
            ));
        }
        let mut text = String::new();
        loop {
            match self.next().await? {
                AgentEvent::Text(chunk) => {
                    text.push_str(&chunk);
                    preview.event(StreamEvent::Text(chunk));
                }
                AgentEvent::Progress => {}
                AgentEvent::Tool(call) => {
                    preview.event(StreamEvent::ToolDone(call.clone()));
                    return Ok(DecisionInput {
                        text,
                        tool_calls: vec![call],
                        usage: TokenUsage::default(),
                    });
                }
                AgentEvent::Finished { usage } => {
                    self.turn_active = false;
                    if text.trim().is_empty() {
                        return Err(LlmError::Incomplete { usage });
                    }
                    return Ok(DecisionInput {
                        text,
                        tool_calls: vec![],
                        usage: usage.unwrap_or_default(),
                    });
                }
                AgentEvent::Failed(_) | AgentEvent::Transient { .. } => unreachable!(),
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
        waiting_request: Option<WaitingRequest>,
    ) -> AgentResult<DecisionInput> {
        let mut preview = self.start_preview(waiting_request).await;
        let result = REQUESTED_MEMORY
            .scope(lookup, async {
                crate::acquisition::FRAME
                    .scope(frame, self.transfer_assignment_input(batch))
                    .await?;
                self.assignment
                    .as_mut()
                    .expect("assignment opened")
                    .action(&mut preview)
                    .await
            })
            .await;
        if result
            .as_ref()
            .is_ok_and(|input| stream::retains_preview(&input.tool_calls))
        {
            self.preview_guard = preview.take_guard();
        }
        result
    }

    async fn transfer_assignment_input(&mut self, batch: InputBatch) -> AgentResult<()> {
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
                let mut content = extract_function_call_output_text(&output);
                if !text.is_empty() {
                    content.push_str("\n\nCurrent Polaris context:\n");
                    content.push_str(&text);
                }
                let is_error = std::mem::take(&mut active.failed);
                active
                    .input(AgentInput::ToolResult {
                        call_id,
                        content,
                        images: batch.output_images,
                        is_error,
                    })
                    .await?;
                active.turn_active = true;
                if !images.is_empty() {
                    active
                        .input(AgentInput::Message {
                            text: "Additional images".into(),
                            images,
                        })
                        .await?;
                }
            } else {
                // After a boundary acknowledgement or plain-text reply the live
                // agent has no in-flight prompt. Always send a message so
                // ScopedSession delivers unread guidance and starts a new turn
                // rather than polling an idle process indefinitely.
                if text.trim().is_empty() && images.is_empty() {
                    text.push_str("Continue from the current state.");
                }
                active.input(AgentInput::Message { text, images }).await?;
                active.turn_active = true;
            }
            return Ok(());
        }

        // Resume the provider's own persisted native session verbatim when one
        // exists. Never synthesize or reconstruct a summary of prior turns.
        let (session_key, resume) = match &self.state.agent_session {
            Some(key) => (key.clone(), true),
            None => (uuid::Uuid::new_v4().to_string(), false),
        };
        if let Some(output) = batch.output {
            let observation = extract_function_call_output_text(&output);
            if !observation.is_empty() && !observation.starts_with("Rejected before execution:") {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str("Last tool observation from the previous session:\n");
                text.push_str(&observation);
            }
            images.extend(batch.output_images);
        }
        if resume && text.trim().is_empty() && images.is_empty() {
            text.push_str("Continue from the current state.");
        }
        let assignment = AgentAssignment {
            model: self.model.clone(),
            instructions: self.instructions(),
            goal: text,
            images,
            // The role can receive addressed instructions while waiting for
            // children. The host also checks the current phase on every call.
            tools: self.functions(true),
            session_key: Some(session_key.clone()),
            resume,
            fork_from: if resume { None } else { self.pending_fork.as_ref().map(|f| f.seed.id.clone()) },
        };
        let client = self.client.agent().expect("agent binding");
        let capabilities = client.capabilities();
        let session = client.start(assignment).await.map_err(provider)?;
        self.assignment = Some(Assignment {
            session,
            capabilities,
            session_key,
            queued: VecDeque::new(),
            seen: HashSet::new(),
            failed: false,
            turn_active: true,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
