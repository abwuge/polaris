//! Keep the retrieval and addressed-message cursors with the actual agent
//! session. A new assignment must reacquire evidence with current permissions.
use super::*;
use crate::llm::{Message, Role};
use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use polaris_core::ImageAttachment;
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use tokio::sync::{broadcast, Mutex};

pub(crate) const AGENT_CONTEXT_REVOKED: &str =
    "记忆或来源权限已变更，代理会话已停止。请继续任务以重新获取授权范围内的资料。";

const CURSOR_STREAM: &str = "agent-cursors";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCursors {
    session_key: String,
    cursors: BTreeMap<String, Value>,
}

struct ContextState {
    store: Arc<Store>,
    task: TaskId,
    agent: AgentId,
    inner: Arc<dyn LlmClient>,
    session_key: Option<String>,
    guidance: bool,
    memory: Option<Arc<MemoryEnricher>>,
    template: LlmRequest,
    cursors: BTreeMap<String, Value>,
    embeddings: u32,
}

fn provider(error: anyhow::Error) -> LlmError {
    LlmError::Provider(error.to_string())
}

fn join(messages: Vec<Message>) -> (String, Vec<ImageAttachment>) {
    let mut text = String::new();
    let mut images = Vec::new();
    for message in messages {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&message.content);
        images.extend(message.images);
    }
    (text, images)
}

impl ContextState {
    async fn persist_cursors(&self) -> Result<()> {
        if let Some(session_key) = &self.session_key {
            self.store
                .put_context_state(
                    self.task,
                    self.agent,
                    CURSOR_STREAM,
                    &PersistedCursors {
                        session_key: session_key.clone(),
                        cursors: self.cursors.clone(),
                    },
                )
                .await?;
        }
        Ok(())
    }

    async fn clear_persisted_session(&self) {
        let _ = self
            .store
            .delete_context_state(self.task, self.agent, CURSOR_STREAM)
            .await;
        if let (Some(session_key), Some(client)) = (&self.session_key, self.inner.agent()) {
            let _ = client.forget(session_key).await;
        }
    }

    async fn guide(
        &self,
        request: &mut LlmRequest,
        staged: &mut BTreeMap<String, Value>,
        frame: Option<&mut crate::acquisition::Frame>,
    ) -> Result<()> {
        if self.guidance {
            crate::chat::prepare_guidance(
                &self.store,
                self.task,
                self.agent,
                request,
                frame.map(|frame| &mut frame.seen),
                staged,
            )
            .await?;
        }
        Ok(())
    }

    async fn deliver<T, F, Fut>(&mut self, mut request: LlmRequest, send: F) -> Result<T>
    where
        F: Fn(LlmRequest) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let mut frame = crate::acquisition::FRAME.try_with(Clone::clone).ok();
        ensure!(
            frame
                .as_ref()
                .is_none_or(|frame| frame.task_tokens_left.is_none()),
            "代理连接无法保证任务 token 上限"
        );
        let mut staged = self.cursors.clone();
        self.guide(&mut request, &mut staged, frame.as_mut())
            .await?;
        let result = if let Some(memory) = &self.memory {
            let enrich = memory.with_context(request, &staged, |request, cursors, revoked, _| {
                let send = &send;
                async move {
                    if revoked.is_some() {
                        return Err(LlmError::Provider(AGENT_CONTEXT_REVOKED.into()));
                    }
                    let result = send(request).await.map_err(provider)?;
                    Ok(((result, cursors), false))
                }
            });
            let outcome = match frame {
                Some(frame) => crate::acquisition::FRAME.scope(frame, enrich).await,
                None => enrich.await,
            };
            let ((result, cursors), _, embeddings) = match outcome {
                Ok(value) => value,
                Err(LlmError::Provider(message)) if message == AGENT_CONTEXT_REVOKED => {
                    self.clear_persisted_session().await;
                    return Err(LlmError::Provider(message).into());
                }
                Err(error) => return Err(error.into()),
            };
            self.embeddings = self.embeddings.saturating_add(embeddings);
            self.cursors = cursors;
            self.persist_cursors().await?;
            result
        } else {
            let result = send(request).await?;
            self.cursors = staged;
            self.persist_cursors().await?;
            result
        };
        Ok(result)
    }
}

#[async_trait]
impl AgentClient for TurnPipeline {
    async fn start(&self, assignment: AgentAssignment) -> Result<Box<dyn AgentSession>> {
        ensure!(
            self.transport.allowance.is_none(),
            "代理连接无法保证任务 token 上限"
        );
        let inner = self.transport.inner.agent().context("当前连接未提供代理")?;
        let template = LlmRequest {
            tools: assignment.tools,
            replay: None,
            context_items: Vec::new(),
            prompt_cache_key: Some(format!("agent:{}", uuid::Uuid::new_v4())),
            model: assignment.model,
            system: None,
            messages: vec![],
            temperature: None,
            max_tokens: None,
        };
        let session_key = assignment.session_key.clone();
        let resume = assignment.resume;
        let saved_cursors = if resume {
            if let Some(key) = &session_key {
                self.transport
                    .store
                    .context_state::<PersistedCursors>(
                        self.transport.task,
                        self.transport.agent,
                        CURSOR_STREAM,
                    )
                    .await?
                    .filter(|saved| saved.session_key == *key)
                    .map(|saved| saved.cursors)
                    .unwrap_or_default()
            } else {
                BTreeMap::new()
            }
        } else {
            BTreeMap::new()
        };
        let mut state = ContextState {
            store: self.transport.store.clone(),
            task: self.transport.task,
            agent: self.transport.agent,
            inner: self.transport.inner.clone(),
            session_key: session_key.clone(),
            guidance: self.guidance,
            memory: self.memory.clone(),
            template,
            cursors: saved_cursors,
            embeddings: 0,
        };
        let mut request = state.template.clone();
        request.system = Some(assignment.instructions);
        request.messages.push(Message {
            role: Role::User,
            content: assignment.goal,
            images: assignment.images,
        });
        // Subscribe before reading the initial messages, including any that
        // arrive while opening the external process.
        let ready = state.store.chat_ready.subscribe();
        let session = state
            .deliver(request, |request| {
                let session_key = session_key.clone();
                async move {
                    let (goal, images) = join(request.messages);
                    inner
                        .start(AgentAssignment {
                            model: request.model,
                            instructions: request.system.unwrap_or_default(),
                            goal,
                            images,
                            tools: request.tools,
                            session_key,
                            resume,
                        })
                        .await
                }
            })
            .await?;
        Ok(Box::new(ScopedSession {
            session,
            state: Mutex::new(state),
            ready: Mutex::new(ready),
            guidance: self.guidance,
            task: self.transport.task,
        }))
    }

    async fn forget(&self, session_key: &str) -> Result<()> {
        let _ = self
            .transport
            .store
            .delete_context_state(self.transport.task, self.transport.agent, CURSOR_STREAM)
            .await;
        if let Some(inner) = self.transport.inner.agent() {
            inner.forget(session_key).await?;
        }
        Ok(())
    }
}

struct ScopedSession {
    session: Box<dyn AgentSession>,
    state: Mutex<ContextState>,
    ready: Mutex<broadcast::Receiver<TaskId>>,
    guidance: bool,
    task: TaskId,
}

impl ScopedSession {
    async fn steer(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        let mut request = state.template.clone();
        let mut cursors = state.cursors.clone();
        state.guide(&mut request, &mut cursors, None).await?;
        if !request.messages.is_empty() {
            let (text, images) = join(request.messages);
            self.session
                .input(AgentInput::Message { text, images })
                .await?;
            state.cursors = cursors;
            state.persist_cursors().await?;
        }
        Ok(())
    }
}

#[async_trait]
impl AgentSession for ScopedSession {
    async fn input(&self, input: AgentInput) -> Result<()> {
        // A new prompt (including a review follow-up) must revalidate access
        // to the existing session. Send terminal acknowledgements and scoped
        // evidence tool results verbatim.
        if !matches!(input, AgentInput::Message { .. })
            && crate::executor::REQUESTED_MEMORY.try_with(|_| ()).is_err()
        {
            return self.session.input(input).await;
        }
        let mut state = self.state.lock().await;
        let mut request = state.template.clone();
        let (content, images, receipt) = match input {
            AgentInput::Message { text, images } => (text, images, None),
            AgentInput::ToolResult {
                call_id,
                content,
                is_error,
            } => (content, vec![], Some((call_id, is_error))),
        };
        request.messages.push(Message {
            role: Role::User,
            content,
            images,
        });
        state
            .deliver(request, |request| {
                let receipt = receipt.clone();
                async move {
                    let (text, images) = join(request.messages);
                    if let Some((call_id, is_error)) = receipt {
                        self.session
                            .input(AgentInput::ToolResult {
                                call_id,
                                content: text,
                                is_error,
                            })
                            .await?;
                        if images.is_empty() {
                            return Ok(());
                        }
                        self.session
                            .input(AgentInput::Message {
                                text: "Images accompanying the latest guidance.".into(),
                                images,
                            })
                            .await
                    } else {
                        self.session
                            .input(AgentInput::Message { text, images })
                            .await
                    }
                }
            })
            .await
    }

    async fn poll(&self) -> Result<Vec<AgentEvent>> {
        // A terminal acknowledgement drains the previous prompt's usage.
        // Do not consume a new instruction while discarding that prompt's text.
        let live = self.guidance && crate::executor::REQUESTED_MEMORY.try_with(|_| ()).is_ok();
        let mut ready = self.ready.lock().await;
        let poll = self.session.poll();
        tokio::pin!(poll);
        let mut events = loop {
            tokio::select! {
                biased;
                result = &mut poll => break result?,
                signal = ready.recv(), if live => match signal {
                    Ok(task) if task != self.task => continue,
                    Err(broadcast::error::RecvError::Closed) => break poll.await?,
                    _ => self.steer().await?,
                }
            }
        };
        for event in &mut events {
            if let AgentEvent::Finished { usage } = event {
                let cost = std::mem::take(&mut self.state.lock().await.embeddings);
                if cost > 0 {
                    let usage = usage.get_or_insert_default();
                    usage.embedding_tokens = usage.embedding_tokens.saturating_add(cost);
                }
            }
        }
        Ok(events)
    }
}
