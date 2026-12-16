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

pub(crate) const AGENT_CURSORS_MISSING: &str = "原生会话的授权游标缺失或不一致";
const CURSOR_STREAM: &str = "agent-cursors";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCursors {
    session_key: String,
    cursors: BTreeMap<String, Value>,
}

impl PersistedCursors {
    /// Guidance and recall are named projections of the same native window.
    /// Reuse its actual key, or refuse to append to an ambiguous window.
    fn cache_key(&self, guidance: bool, memory: bool) -> Option<String> {
        let (_, key) = self.cursors.first_key_value()?.0.split_once(':')?;
        (key.starts_with("agent:")
            && self.cursors.len() == usize::from(guidance) + usize::from(memory)
            && (!guidance || self.cursors.contains_key(&format!("guidance:{key}")))
            && (!memory || self.cursors.contains_key(&format!("memory:{key}"))))
            .then(|| key.to_owned())
    }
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
    async fn commit_cursors(&mut self, next: BTreeMap<String, Value>) -> Result<()> {
        if self.cursors == next {
            return Ok(());
        }
        self.cursors = if let Some(session_key) = &self.session_key {
            let saved = PersistedCursors {
                session_key: session_key.clone(),
                cursors: next,
            };
            self.store
                .put_context_state(self.task, self.agent, CURSOR_STREAM, &saved)
                .await?;
            saved.cursors
        } else {
            next
        };
        Ok(())
    }

    async fn clear_persisted_session(&self) {
        if let (Some(key), Some(client)) = (&self.session_key, self.inner.agent()) {
            let _ = forget_session(&self.store, self.task, self.agent, client, key).await;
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
        self.deliver_guided(request, staged, frame, send).await
    }

    async fn deliver_guided<T, F, Fut>(
        &mut self, request: LlmRequest, staged: BTreeMap<String, Value>,
        frame: Option<crate::acquisition::Frame>, send: F,
    ) -> Result<T>
    where
        F: Fn(LlmRequest) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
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
            self.commit_cursors(cursors).await?;
            result
        } else {
            let result = send(request).await?;
            self.commit_cursors(staged).await?;
            result
        };
        Ok(result)
    }
}

async fn forget_session(
    store: &Store,
    task: TaskId,
    agent: AgentId,
    client: &dyn AgentClient,
    key: &str,
) -> Result<()> {
    // A late close must not delete the new session's cursor or another role's
    // plugin state. The native key is scoped by the same owner as the cursor.
    let removed = sqlx::query(
        "DELETE FROM context_state WHERE task_id=? AND agent_id=? AND stream=?
         AND json_extract(body,'$.session_key')=?",
    )
    .bind(task.to_string())
    .bind(agent.to_string())
    .bind(CURSOR_STREAM)
    .bind(key)
    .execute(&store.pool)
    .await?;
    if removed.rows_affected() != 0 {
        client.forget(key).await?;
    }
    Ok(())
}

#[async_trait]
impl AgentClient for TurnPipeline {
    async fn start(&self, assignment: AgentAssignment) -> Result<Box<dyn AgentSession>> {
        ensure!(
            self.transport.allowance.is_none(),
            "代理连接无法保证任务 token 上限"
        );
        let inner = self.transport.inner.agent().context("当前连接未提供代理")?;
        let task = self.transport.task;
        let agent = self.transport.agent;
        let session_key = assignment.session_key;
        let resume = assignment.resume;
        let (cache_key, cursors) = if resume {
            let key = session_key.as_deref().context(AGENT_CURSORS_MISSING)?;
            let saved = self.transport.store
                .context_state::<PersistedCursors>(task, agent, CURSOR_STREAM)
                .await?
                .filter(|saved| saved.session_key == key)
                .context(AGENT_CURSORS_MISSING)?;
            let stream = saved.cache_key(self.guidance, self.memory.is_some())
                .context(AGENT_CURSORS_MISSING)?;
            (stream, saved.cursors)
        } else {
            let id = session_key.as_deref().map(crate::util::hash)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            (format!("agent:{task}:{agent}:{id}"), BTreeMap::new())
        };
        let template = LlmRequest {
            tools: assignment.tools,
            replay: None,
            context_items: Vec::new(),
            prompt_cache_key: Some(cache_key),
            model: assignment.model,
            system: None,
            messages: vec![],
            temperature: None,
            max_tokens: None,
        };
        let mut state = ContextState {
            store: self.transport.store.clone(),
            task,
            agent,
            inner: self.transport.inner.clone(),
            session_key: session_key.clone(),
            guidance: self.guidance,
            memory: self.memory.clone(),
            template,
            cursors,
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
        if let Some(inner) = self.transport.inner.agent() {
            forget_session(
                &self.transport.store,
                self.transport.task,
                self.transport.agent,
                inner,
                session_key,
            ).await?;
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
            if let Some(memory) = &state.memory {
                let key = request.prompt_cache_key.as_deref().context(AGENT_CURSORS_MISSING)?;
                // Live steering normally forwards guidance only. An explicit
                // reference needs the same authorized, budgeted read as an
                // assignment, not a second prompt or a copy in chat history.
                let selected = crate::chat::guidance_reference(key, &cursors);
                if selected.is_some() && selected != crate::chat::guidance_reference(key, &state.cursors) {
                    let deliver = state.deliver_guided(request, cursors, None, |request| async move {
                        let (text, images) = join(request.messages);
                        self.session.input(AgentInput::Message { text, images }).await
                    });
                    return crate::executor::REQUESTED_MEMORY.scope(None, deliver).await;
                }
                let cursor = cursors.get(&format!("memory:{key}")).context(AGENT_CURSORS_MISSING)?;
                if !memory.authorized_cursor(cursor).await? {
                    state.clear_persisted_session().await;
                    return Err(LlmError::Provider(AGENT_CONTEXT_REVOKED.into()).into());
                }
            }
            let (text, images) = join(request.messages);
            self.session
                .input(AgentInput::Message { text, images })
                .await?;
            state.commit_cursors(cursors).await?;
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
