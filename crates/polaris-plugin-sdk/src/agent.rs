//! A role assignment runs inside the provider's agent, with scoped host tools.
//! An agent never receives a raw inference request or replay history.
use crate::llm::{FunctionCall, ModelId, TokenUsage};
use anyhow::Result;
use async_trait::async_trait;
use polaris_core::ImageAttachment;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Returned by `AgentSession::input(AgentInput::ToolResult { .. })` when the
/// agent runtime dropped or timed out the in-flight tool callback before the
/// host finished executing the tool. The host may close the stale session and
/// resume the persisted native session with the saved tool observation.
pub const TOOL_CALLBACK_EXPIRED: &str = "工具回调已超时或被代理取消，需要恢复会话以继续";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentAssignment {
    pub model: ModelId,
    pub instructions: String,
    pub goal: String,
    pub images: Vec<ImageAttachment>,
    /// Named functions with description and JSON Schema parameters.
    pub tools: Vec<Value>,
    /// Opaque plugin-managed session key for persisting and resuming the
    /// agent's native context verbatim across retries, follow-ups, and restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// Resume the persisted native session for `session_key` verbatim
    /// instead of starting a fresh session.
    #[serde(default)]
    pub resume: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentInput {
    ToolResult {
        call_id: String,
        content: String,
        is_error: bool,
    },
    Message {
        text: String,
        images: Vec<ImageAttachment>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentEvent {
    Text(String),
    /// Only an actual call to the scoped tool service can emit this event.
    Tool(FunctionCall),
    /// One prompt completed. A follow-up can continue this assignment.
    Finished {
        usage: Option<TokenUsage>,
    },
    Failed(String),
}

#[async_trait]
pub trait AgentSession: Send + Sync {
    async fn input(&self, input: AgentInput) -> Result<()>;
    async fn poll(&self) -> Result<Vec<AgentEvent>>;
}

#[async_trait]
pub trait AgentClient: Send + Sync {
    async fn start(&self, assignment: AgentAssignment) -> Result<Box<dyn AgentSession>>;

    /// Delete any plugin-managed persisted native session state for `session_key`.
    async fn forget(&self, _session_key: &str) -> Result<()> {
        Ok(())
    }
}
