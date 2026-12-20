//! Antigravity adapter over the shared `polaris_plugin_sdk::mcp_bridge`.
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use polaris_plugin_sdk::{
    agent::{AgentEvent, McpToolMode},
    mcp_bridge::{self, McpBridgeConfig},
};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::Config;

pub struct Server {
    inner: mcp_bridge::Server,
    config: Arc<Config>,
}

impl Server {
    pub async fn open(
        functions: Vec<Value>,
        events: mpsc::Sender<AgentEvent>,
        config: Arc<Config>,
    ) -> Result<Self> {
        let bridge_config = McpBridgeConfig {
            server_name: "polaris".to_owned(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            tool_mode: McpToolMode::WrappedCallMcpTool,
            clients: config.clients,
            header: config.header,
            body: config.body,
            body_bytes: config.body_bytes,
            page: config.page,
            session_meta_key: Some("antigravity.google/conversation_id".to_owned()),
            require_bearer: false,
        };
        let inner = mcp_bridge::Server::open(functions, events, bridge_config).await?;
        Ok(Self { inner, config })
    }

    pub fn expired(&self) -> Arc<Mutex<HashSet<String>>> {
        self.inner.expired()
    }

    pub async fn callback_expired(&self) {
        self.inner.callback_expired().await
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn servers(&self) -> Value {
        self.inner.acp_servers_json()
    }

    pub fn append_reference(&self, instructions: &mut String) {
        self.inner.append_reference(instructions);
    }

    pub fn bind(&self, id: &str) -> Result<()> {
        self.inner.bind(id)
    }

    pub fn permits(&self, params: &Value) -> bool {
        let call = &params["toolCall"];
        let arguments = &call["rawInput"];
        self.inner.matches_session(&params["sessionId"])
            && call["name"] == "call_mcp_tool"
            && arguments["ServerName"] == "polaris"
            && self.inner.has_tool(&arguments["ToolName"])
    }

    pub fn awaiting_host(&self) -> bool {
        self.inner.awaiting_host()
    }

    pub fn reply(
        &self,
        id: &str,
        content: String,
        images: Vec<polaris_core::ImageAttachment>,
        is_error: bool,
    ) -> Result<()> {
        self.inner.reply(id, content, images, is_error)
    }

    pub async fn serve(&self) -> Result<()> {
        self.inner.serve().await
    }
}
