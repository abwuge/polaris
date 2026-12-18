//! A role assignment runs inside the provider's agent, with scoped host tools.
//! An agent never receives a raw inference request or replay history.
use crate::llm::{FunctionCall, ModelId, TokenUsage, TransientKind};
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
    /// A live, host-issued common session handle, never a model argument.
    /// Only used to create an independent first turn; resume uses its own key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_from: Option<String>,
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
    /// Non-text activity (such as model thinking or tool-call progress)
    /// proving the remote session is actively advancing.
    Progress,
    /// Only an actual call to the scoped tool service can emit this event.
    Tool(FunctionCall),
    /// One prompt completed. A follow-up can continue this assignment.
    Finished {
        usage: Option<TokenUsage>,
    },
    Failed(String),
    /// A retryable transport, timeout, or rate-limit failure. The host may
    /// back off and retry or resume the persisted native session.
    Transient {
        kind: TransientKind,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after: Option<std::time::Duration>,
    },
}

#[async_trait]
pub trait AgentSession: Send + Sync {
    async fn input(&self, input: AgentInput) -> Result<()>;
    async fn poll(&self) -> Result<Vec<AgentEvent>>;
}

/// Keeping this handle alive pins the sealed, read-only native checkpoint.
pub struct SharedSession {
    pub id: String,
    pub session: Box<dyn AgentSession>,
}

#[async_trait]
pub trait AgentClient: Send + Sync {
    async fn start(&self, assignment: AgentAssignment) -> Result<Box<dyn AgentSession>>;

    /// Optional native support. This runs a single read-only turn without
    /// branch goals, private guidance, or the parent model's history.
    async fn start_shared(&self, _assignment: AgentAssignment) -> Result<Option<SharedSession>> {
        Ok(None)
    }

    /// Delete any plugin-managed persisted native session state for `session_key`.
    async fn forget(&self, _session_key: &str) -> Result<()> {
        Ok(())
    }
}
