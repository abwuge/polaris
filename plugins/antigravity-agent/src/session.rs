use std::{
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use polaris_plugin_sdk::agent::{AgentAssignment, AgentEvent, AgentInput};
use tokio::{
    sync::{mpsc, oneshot, Mutex, OwnedMutexGuard},
    task::JoinHandle,
    time::timeout,
};

use crate::{acp, mcp::Server};

pub const CLOSED: &str = "Antigravity 会话已关闭";

pub struct Session {
    events: Arc<Events>,
    messages: mpsc::Sender<acp::Message>,
    server: Weak<Server>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Session {
    pub async fn start(
        mut assignment: AgentAssignment,
        email: String,
        data_dir: PathBuf,
        profile_id: String,
        key_guard: Option<OwnedMutexGuard<()>>,
    ) -> Result<Self> {
        let (tx, events) = mpsc::channel(128);
        let (messages, rx) = mpsc::channel(16);
        let (stop, cancelled) = oneshot::channel();
        let endpoint =
            Arc::new(Server::open(std::mem::take(&mut assignment.tools), tx.clone()).await?);
        endpoint.append_reference(&mut assignment.instructions);
        let server = Arc::downgrade(&endpoint);
        let task = tokio::spawn(async move {
            let _guard = key_guard;
            let result = acp::run(
                assignment,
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
                let _ = tx.send(AgentEvent::Failed(error.to_string())).await;
            }
        });
        Ok(Self {
            events: Arc::new(Events(Mutex::new(events))),
            server,
            stop,
            task,
            messages,
        })
    }

    pub fn events(&self) -> Arc<Events> {
        self.events.clone()
    }

    pub fn input(&self, input: AgentInput) -> Result<()> {
        match input {
            AgentInput::ToolResult {
                call_id,
                content,
                is_error,
            } => self
                .server
                .upgrade()
                .context(CLOSED)?
                .reply(&call_id, content, is_error),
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
        drop(self.events);
        if timeout(Duration::from_secs(5), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
    }
}

pub struct Events(Mutex<mpsc::Receiver<AgentEvent>>);

impl Events {
    pub async fn poll(&self) -> Result<Vec<AgentEvent>> {
        let mut queue = self.0.try_lock().context("此会话已有等待中的事件读取")?;
        let mut batch = Vec::new();
        let received = timeout(Duration::from_secs(10), queue.recv_many(&mut batch, 64)).await;
        ensure!(!matches!(received, Ok(0)), CLOSED);
        Ok(batch)
    }
}
