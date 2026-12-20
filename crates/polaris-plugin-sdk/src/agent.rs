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

/// Returned by `AgentSession::input(..)` when the external agent session has
/// already closed while the host was executing a tool or between turns. The
/// runtime drains queued events so any underlying `Transient`/`Failed` error
/// surfaces instead of a generic closed-session error.
pub const AGENT_SESSION_CLOSED: &str = "代理会话已关闭";

/// Returns `true` when an agent input error represents a closed external agent
/// session whose queued events should be drained for the underlying failure.
pub fn is_session_closed_error(message: &str) -> bool {
    message == AGENT_SESSION_CLOSED
}

/// How an external agent exposes Polaris MCP tools to its underlying model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpToolMode {
    /// Native MCP client exposes each Polaris tool directly by name (e.g.
    /// Claude Code `--mcp-config` or standard MCP clients).
    #[default]
    Flat,
    /// Host agent wraps MCP tools behind a generic dispatcher (e.g. Antigravity
    /// `call_mcp_tool(ServerName="polaris", ToolName=..., Arguments=...)`).
    WrappedCallMcpTool,
}

fn default_true() -> bool {
    true
}

/// Structured capabilities declared by an external agent plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    /// Whether the agent supports resuming a persisted native session verbatim
    /// via `session_key` + `resume: true`.
    #[serde(default)]
    pub native_resume: bool,
    /// Whether the agent supports native shared read-only session creation and
    /// branching (`start_shared` + `fork_from`).
    #[serde(default)]
    pub native_fork: bool,
    /// Whether the plugin implements account sign-in / quota RPCs.
    #[serde(default)]
    pub account_management: bool,
    /// Whether the plugin isolates third-party local memory/config directories
    /// so Polaris MemoryService remains the sole long-term memory source.
    #[serde(default)]
    pub local_memory_isolated: bool,
    /// How Polaris MCP tools are exposed to the external agent's model.
    #[serde(default)]
    pub mcp_tool_mode: McpToolMode,
    /// Whether `AgentSession::input` failing with `AGENT_SESSION_CLOSED` may
    /// still have an underlying `Transient` or `Failed` event buffered in `poll()`.
    #[serde(default = "default_true")]
    pub drain_events_on_session_close: bool,
    /// Whether read-only review turns run natively inside the agent session
    /// without host-side empty-reason continuation prompts.
    #[serde(default = "default_true")]
    pub native_review_turns: bool,
}

impl Default for AgentCapabilities {
    fn default() -> Self {
        Self {
            native_resume: false,
            native_fork: false,
            account_management: false,
            local_memory_isolated: false,
            mcp_tool_mode: McpToolMode::Flat,
            drain_events_on_session_close: true,
            native_review_turns: true,
        }
    }
}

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
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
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
    /// Declare structured capabilities supported by this external agent.
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::default()
    }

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
