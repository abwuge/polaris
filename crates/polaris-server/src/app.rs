//! Server-wide application state.

use std::sync::Arc;

use polaris_protocol::{PendingAccountLogin, ServerEvent};
use polaris_runtime::Store;
use tokio::sync::broadcast;

use crate::git_commits::GitCommitCache;
use crate::runtime_pool::RuntimePool;

pub struct PendingLogin {
    pub id: uuid::Uuid,
    pub seq: u64,
    pub attempt_id: Option<String>,
    pub connection: PendingAccountLogin,
    pub task: tokio::task::JoinHandle<()>,
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub plugins: Option<Arc<crate::plugins::Plugins>>,
    pub models: Arc<polaris_runtime::llm::models::Models>,
    pub memory: Arc<polaris_runtime::memory::MemoryService>,
    pub tools: polaris_runtime::ToolRegistry,
    pub pool: Arc<RuntimePool>,
    pub git_commits: Arc<GitCommitCache>,
    pub login: Arc<tokio::sync::Mutex<Option<PendingLogin>>>,
    /// Global broadcast channel for alerts + config-change notifications.
    pub global_tx: broadcast::Sender<ServerEvent>,
    /// Auth token (32-byte hex). Clients must present this in Hello.
    pub token: String,
    pub server_id: uuid::Uuid,
    pub server_version: String,
}

impl AppState {
    pub fn broadcast_global(&self, ev: ServerEvent) {
        let _ = self.global_tx.send(ev);
    }
}
