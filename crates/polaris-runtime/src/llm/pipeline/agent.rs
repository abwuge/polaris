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

pub(crate) const AGENT_CURSORS_MISSING: &str = "原生会话的授权游标缺失或不一致";
const CURSOR_STREAM: &str = "agent-cursors";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCursors {
    session_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_key: Option<String>,
    cursors: BTreeMap<String, Value>,
}

impl PersistedCursors {
    /// Guidance and recall are named projections of the same native window.
    /// Reuse its actual key, or refuse to append to an ambiguous window.
    fn cache_key(&self, guidance: bool, memory: bool) -> Option<String> {
        let expected_count = usize::from(guidance) + usize::from(memory);
        if expected_count == 0 {
            return self
                .cursors
                .is_empty()
                .then(|| self.cache_key.clone())
                .flatten()
                .filter(|key| key.starts_with("agent:"));
        }
        let derived = self
            .cursors
            .first_key_value()
            .and_then(|(k, _)| k.split_once(':').map(|(_, rest)| rest))
            .or(self.cache_key.as_deref())?;
        (derived.starts_with("agent:")
            && self.cursors.len() == expected_count
            && (!guidance || self.cursors.contains_key(&format!("guidance:{derived}")))
            && (!memory || self.cursors.contains_key(&format!("memory:{derived}"))))
            .then(|| derived.to_owned())
    }
}

struct ContextState {
    store: Arc<Store>,
    task: TaskId,
    agent: AgentId,
    session_key: Option<String>,
    persisted: bool,
    guidance: bool,
    memory: Option<Arc<MemoryEnricher>>,
    template: LlmRequest,
    cursors: BTreeMap<String, Value>,
    memory_usage: crate::llm::TokenUsage,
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
        if self.persisted && self.cursors == next {
            return Ok(());
        }
        self.cursors = if let Some(session_key) = &self.session_key {
            let saved = PersistedCursors {
                session_key: session_key.clone(),
                cache_key: self.template.prompt_cache_key.clone(),
                cursors: next,
            };
            self.store
                .put_context_state(self.task, self.agent, CURSOR_STREAM, &saved)
                .await?;
            self.persisted = true;
            saved.cursors
        } else {
            self.persisted = true;
            next
        };
        Ok(())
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
            let enrich = memory.with_context(request, &staged, |request, cursors, _revoked, _| {
                let send = &send;
                async move {
                    let result = send(request).await.map_err(provider)?;
                    Ok(((result, cursors), false))
                }
            });
            let outcome = match frame {
                Some(frame) => crate::acquisition::FRAME.scope(frame, enrich).await,
                None => enrich.await,
            };
            let ((result, cursors), _, memory_usage) = outcome?;
            self.memory_usage.add(memory_usage);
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
            session_key: session_key.clone(),
            persisted: resume,
            guidance: self.guidance,
            memory: self.memory.clone(),
            template,
            cursors,
            memory_usage: Default::default(),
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
                let fork_from = assignment.fork_from.clone();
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
                            fork_from,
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
                let cost = std::mem::take(&mut self.state.lock().await.memory_usage);
                if cost.total() > 0 {
                    usage.get_or_insert_default().add(cost);
                }
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_cursors_resolve_cache_key_with_or_without_guidance_and_memory() {
        let bare = PersistedCursors {
            session_key: "sess-b".into(),
            cache_key: Some("agent:t1:a1:hash".into()),
            cursors: BTreeMap::new(),
        };
        assert_eq!(bare.cache_key(false, false).as_deref(), Some("agent:t1:a1:hash"));
        assert_eq!(bare.cache_key(true, false), None);

        let mut cursors = BTreeMap::new();
        cursors.insert("guidance:agent:t1:a1:hash".into(), Value::Null);
        cursors.insert("memory:agent:t1:a1:hash".into(), Value::Null);
        let full = PersistedCursors {
            session_key: "sess-b".into(),
            cache_key: Some("agent:t1:a1:hash".into()),
            cursors,
        };
        assert_eq!(full.cache_key(true, true).as_deref(), Some("agent:t1:a1:hash"));
        assert_eq!(full.cache_key(true, false), None);
    }
}
