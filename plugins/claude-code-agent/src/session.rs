use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex, Weak},
};

use anyhow::{bail, ensure, Context, Result};
use polaris_core::ProviderProfile;
use polaris_plugin_sdk::{
    agent::{
        AgentAssignment, AgentEvent, AgentInput, McpToolMode, AGENT_SESSION_CLOSED,
        TOOL_CALLBACK_EXPIRED,
    },
    mcp_bridge::{McpBridgeConfig, Server},
};
use tokio::{
    sync::{mpsc, oneshot, Mutex},
    task::JoinHandle,
    time::timeout,
};

use crate::{claude, store::SharedProfile, Config};

pub enum Origin {
    Independent,
    Collect(Arc<SharedProfile>),
    Branch(Arc<SharedProfile>),
}

pub struct Session {
    pub shared: Option<Arc<SharedProfile>>,
    pub session_key: Option<String>,
    events: Arc<Events>,
    messages: mpsc::Sender<claude::Message>,
    server: Weak<Server>,
    expired: Arc<StdMutex<HashSet<String>>>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        mut assignment: AgentAssignment,
        origin: Origin,
        profile: ProviderProfile,
        api_key: Option<String>,
        data_dir: PathBuf,
        config: Arc<Config>,
    ) -> Result<Self> {
        let (tx, events) = mpsc::channel(config.events);
        let (messages, rx) = mpsc::channel(config.messages);
        let (stop, cancelled) = oneshot::channel();
        let session_key = if matches!(origin, Origin::Collect(_)) {
            None
        } else {
            assignment.session_key.clone()
        };
        let bridge_config = McpBridgeConfig {
            server_name: "polaris".to_owned(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            tool_mode: McpToolMode::Flat,
            clients: config.clients,
            header: config.header,
            body: config.body,
            body_bytes: config.body_bytes,
            page: config.page,
            session_meta_key: None,
            require_bearer: true,
        };
        let endpoint = Arc::new(
            Server::open(std::mem::take(&mut assignment.tools), tx.clone(), bridge_config).await?,
        );
        endpoint.append_reference(&mut assignment.instructions);
        let server = Arc::downgrade(&endpoint);
        let expired = endpoint.expired();
        let shared = match &origin {
            Origin::Collect(source) => Some(source.clone()),
            _ => None,
        };
        let run_config = config.clone();
        let task = tokio::spawn(async move {
            let result = claude::run(
                assignment,
                origin,
                &endpoint,
                &tx,
                rx,
                cancelled,
                &profile,
                api_key,
                &data_dir,
                &run_config,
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
                if self.expired.lock().unwrap().remove(&call_id) {
                    bail!(TOOL_CALLBACK_EXPIRED);
                }
                self.server
                    .upgrade()
                    .context(AGENT_SESSION_CLOSED)?
                    .reply(&call_id, content, images, is_error)
            }
            AgentInput::Message { text, images } => {
                self.messages.try_send((text, images)).map_err(|e| match e {
                    mpsc::error::TrySendError::Closed(_) => anyhow::anyhow!(AGENT_SESSION_CLOSED),
                    mpsc::error::TrySendError::Full(_) => {
                        anyhow::anyhow!("Claude Code 待处理消息过多")
                    }
                })
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.stop.send(());
        if timeout(self.events.config.session_close, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = self.task.await;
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
            .map_err(|_| anyhow::anyhow!("Claude Code 会话只允许同时存在一个轮询"))?;
        let mut out = Vec::new();
        let Ok(first) = timeout(self.config.poll, queue.recv()).await else {
            return Ok(out);
        };
        let Some(first) = first else {
            bail!(AGENT_SESSION_CLOSED);
        };
        out.push(first);
        while out.len() < self.config.batch {
            match queue.try_recv() {
                Ok(event) => out.push(event),
                Err(_) => break,
            }
        }
        ensure!(!out.is_empty(), AGENT_SESSION_CLOSED);
        Ok(out)
    }
}
