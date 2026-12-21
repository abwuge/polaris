use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex, Weak},
};

use anyhow::{bail, ensure, Context, Result};
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentEvent, AgentInput, AGENT_SESSION_CLOSED, TOOL_CALLBACK_EXPIRED,
};
use tokio::{
    sync::{mpsc, oneshot, Mutex},
    task::JoinHandle,
    time::{timeout, Duration},
};

use crate::{acp, mcp::Server, store::SharedProfile, Config};

pub enum Origin {
    Independent,
    Collect(Arc<SharedProfile>),
    Branch(Arc<SharedProfile>),
}

pub const CLOSED: &str = AGENT_SESSION_CLOSED;

fn take_expired(expired: &StdMutex<HashSet<String>>, call_id: &str) -> bool {
    expired
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(call_id)
}

pub struct Session {
    pub shared: Option<Arc<SharedProfile>>,
    session_key: Option<String>,
    events: Arc<Events>,
    messages: mpsc::Sender<acp::Message>,
    server: Weak<Server>,
    expired: Arc<StdMutex<HashSet<String>>>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Session {
    pub async fn start(
        mut assignment: AgentAssignment,
        origin: Origin,
        email: String,
        data_dir: PathBuf,
        profile_id: String,
        config: Arc<Config>,
    ) -> Result<Self> {
        let session_key = assignment.session_key.clone();
        let (tx, events) = mpsc::channel(config.events);
        let (messages, rx) = mpsc::channel(config.messages);
        let (stop, cancelled) = oneshot::channel();
        let endpoint = Arc::new(
            Server::open(
                std::mem::take(&mut assignment.tools),
                tx.clone(),
                config.clone(),
            )
            .await?,
        );
        endpoint.append_reference(&mut assignment.instructions);
        let server = Arc::downgrade(&endpoint);
        let expired = endpoint.expired();
        let shared = match &origin {
            Origin::Collect(source) => Some(source.clone()),
            _ => None,
        };
        let task = tokio::spawn(async move {
            let result = acp::run(
                assignment,
                origin,
                &endpoint,
                &tx,
                rx,
                cancelled,
                &email,
                &data_dir,
                &profile_id,
            )
            .await;
            drop(endpoint);
            if let Err(error) = result {
                let event = match crate::cli::transient_failure(&error) {
                    Some(transient) => AgentEvent::Transient {
                        kind: transient.kind,
                        message: transient.message.clone(),
                        retry_after: transient.retry_after,
                    },
                    None => AgentEvent::Failed(error.to_string()),
                };
                let _ = tx.send(event).await;
            }
        });
        Ok(Self {
            shared,
            session_key,
            events: Arc::new(Events {
                queue: Mutex::new(events),
                config,
            }),
            server,
            expired,
            stop,
            task,
            messages,
        })
    }

    pub fn session_key(&self) -> Option<&str> {
        self.session_key.as_deref()
    }

    pub fn events(&self) -> Arc<Events> {
        self.events.clone()
    }

    pub fn input(&self, input: AgentInput) -> Result<()> {
        match input {
            AgentInput::ToolResult {
                call_id,
                content,
                images,
                is_error,
            } => {
                if take_expired(&self.expired, &call_id) {
                    bail!(TOOL_CALLBACK_EXPIRED);
                }
                self.server
                    .upgrade()
                    .context(CLOSED)?
                    .reply(&call_id, content, images, is_error)
            }
            AgentInput::Message { text, images } => {
                self.messages.try_send((text, images)).map_err(|e| match e {
                    mpsc::error::TrySendError::Closed(_) => anyhow::anyhow!(CLOSED),
                    mpsc::error::TrySendError::Full(_) => {
                        anyhow::anyhow!("Antigravity 待处理消息过多")
                    }
                })
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.stop.send(());
        let deadline = self.events.config.session_close;
        drop(self.events);
        if timeout(deadline, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = timeout(Duration::from_secs(1), &mut self.task).await;
        }
    }
}

pub struct Events {
    queue: Mutex<mpsc::Receiver<AgentEvent>>,
    config: Arc<Config>,
}

impl Events {
    pub async fn poll(&self) -> Result<Vec<AgentEvent>> {
        let mut queue = self
            .queue
            .try_lock()
            .context("此会话已有等待中的事件读取")?;
        let mut batch = Vec::new();
        let received = timeout(
            self.config.poll,
            queue.recv_many(&mut batch, self.config.batch),
        )
        .await;
        ensure!(!matches!(received, Ok(0)), CLOSED);
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_expired_recovers_from_poisoned_mutex() {
        let expired = Arc::new(StdMutex::new(HashSet::from([String::from("call-1")])));
        let poisoned = expired.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        assert!(expired.is_poisoned());
        assert!(take_expired(&expired, "call-1"));
        assert!(!take_expired(&expired, "call-1"));
    }
}
