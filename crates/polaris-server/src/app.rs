//! Server-wide application state.

use std::sync::Arc;

use polaris_protocol::ServerEvent;
use polaris_runtime::Store;
use tokio::sync::broadcast;

use crate::runtime_pool::RuntimePool;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub pool: Arc<RuntimePool>,
    /// Global broadcast channel for alerts + config-change notifications.
    pub global_tx: broadcast::Sender<ServerEvent>,
    /// Auth token (32-byte hex). Clients must present this in Hello.
    pub token: String,
    pub server_id: uuid::Uuid,
    pub server_version: String,
    /// Pre-rendered index.html with token / server_id / cache-bust key
    /// substituted in. None when no web dir was provided.
    pub index_html: Option<Arc<String>>,
}

impl AppState {
    pub fn broadcast_global(&self, ev: ServerEvent) {
        let _ = self.global_tx.send(ev);
    }
}
