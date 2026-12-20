//! Generic out-of-process tool plugin contract.
//!
//! Tool plugins run in isolated worker processes over `plugin_io` JSON-lines IPC.
//! They expose typed JSON Schema tools, may return multimodal image attachments
//! (such as desktop screenshots) alongside text, and cooperate with the host's
//! pre-execution confirmation and emergency-stop gates.

use std::sync::Arc;

use async_trait::async_trait;
use polaris_core::ImageAttachment;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::plugin_io::Worker;

/// Coarse risk tier declared by a tool plugin for each tool or specific action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRiskLevel {
    /// Read-only inspection (e.g., screenshot, UI tree, status, app list).
    #[default]
    ReadOnly,
    /// Routine interactive mutation (e.g., scroll, focus, non-destructive click).
    Standard,
    /// Sensitive mutation (e.g., typing text, submitting forms, cross-app actions).
    Sensitive,
    /// High-impact or potentially irreversible action (e.g., quit app, delete).
    Destructive,
}

/// A single tool exposed by a `PluginKind::Tool` plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Tool identifier local to the plugin (lowercase ASCII letters, digits, underscores).
    pub name: String,
    /// Short model-facing description of what the tool does and its coordinate/safety rules.
    pub description: String,
    /// JSON Schema object describing the tool's parameters (must have `"type": "object"`).
    pub parameters: Value,
    #[serde(default)]
    pub risk: ToolRiskLevel,
    /// Whether this tool may return image attachments in its output.
    #[serde(default)]
    pub supports_multimodal: bool,
    /// Optional role allowlist (`"assistant"`, `"tech_director"`, `"executor"`).
    /// Empty means available to all execution roles (assistant, tech_director, executor).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_roles: Vec<String>,
}

/// Invocation payload sent from the host to a tool plugin worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInvokeRequest {
    pub tool: String,
    pub arguments: Value,
    pub intent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Strictly host-controlled confirmation bit. Never populated directly from model arguments.
    #[serde(default)]
    pub confirmed: bool,
}

/// Image returned by a tool call along with a compact summary used when folding older frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolImageOutput {
    pub image: ImageAttachment,
    pub summary: String,
}

/// Pre-execution confirmation challenge returned by a tool plugin when an action
/// requires explicit human approval under the active safety policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolConfirmationRequest {
    pub action_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_app: Option<String>,
    pub risk: ToolRiskLevel,
    pub reason: String,
}

/// Result returned by a tool plugin worker for one tool invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInvokeResponse {
    pub output: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ToolImageOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_confirmation: Option<ToolConfirmationRequest>,
    #[serde(default)]
    pub emergency_stopped: bool,
}

impl ToolInvokeResponse {
    pub fn ok(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            is_error: false,
            images: Vec::new(),
            requires_confirmation: None,
            emergency_stopped: false,
        }
    }

    pub fn err(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            is_error: true,
            images: Vec::new(),
            requires_confirmation: None,
            emergency_stopped: false,
        }
    }

    pub fn with_images(mut self, images: Vec<ToolImageOutput>) -> Self {
        self.images = images;
        self
    }

    pub fn confirmation_required(
        output: impl Into<String>,
        confirmation: ToolConfirmationRequest,
    ) -> Self {
        Self {
            output: output.into(),
            is_error: true,
            images: Vec::new(),
            requires_confirmation: Some(confirmation),
            emergency_stopped: false,
        }
    }

    pub fn emergency_stop(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            is_error: true,
            images: Vec::new(),
            requires_confirmation: None,
            emergency_stopped: true,
        }
    }
}

/// Shared runtime interface for out-of-process or mock tool plugins.
#[async_trait]
pub trait ToolProvider: Send + Sync {
    fn plugin_id(&self) -> &str;
    fn namespace(&self) -> &str;
    fn available(&self) -> bool {
        true
    }
    async fn list_tools(&self) -> Result<Vec<ToolSpec>, String>;
    async fn invoke(&self, request: ToolInvokeRequest) -> Result<ToolInvokeResponse, String>;
    async fn reset_emergency_stop(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Generic out-of-process tool plugin adapter over `plugin_io`.
pub struct WorkerToolProvider {
    pub plugin_id: String,
    pub namespace: String,
    pub worker: Arc<Worker>,
}

#[async_trait]
impl ToolProvider for WorkerToolProvider {
    fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    fn namespace(&self) -> &str {
        &self.namespace
    }

    fn available(&self) -> bool {
        self.worker.is_alive()
    }

    async fn list_tools(&self) -> Result<Vec<ToolSpec>, String> {
        self.worker
            .call("list_tools", serde_json::json!({}))
            .await
            .map_err(|error| error.to_string())
    }

    async fn invoke(&self, request: ToolInvokeRequest) -> Result<ToolInvokeResponse, String> {
        self.worker
            .call("invoke_tool", request)
            .await
            .map_err(|error| error.to_string())
    }

    async fn reset_emergency_stop(&self) -> Result<(), String> {
        self.worker
            .call::<Value>("reset_emergency_stop", serde_json::json!({}))
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// Validates a tool namespace or local tool identifier (`^[a-z][a-z0-9_]{1,max}$`).
pub fn is_valid_tool_ident(value: &str, max_len: usize) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > max_len {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Computes the canonical model-facing tool name for `(namespace, tool_name)`.
pub fn exposed_tool_name(namespace: &str, tool_name: &str) -> String {
    let prefix = format!("{namespace}_");
    if tool_name.starts_with(&prefix) {
        tool_name.to_owned()
    } else {
        format!("{prefix}{tool_name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposed_name_avoids_duplicate_namespace_prefix() {
        assert_eq!(
            exposed_tool_name("computer_use", "screenshot"),
            "computer_use_screenshot"
        );
        assert_eq!(
            exposed_tool_name("computer_use", "computer_use_screenshot"),
            "computer_use_screenshot"
        );
    }

    #[test]
    fn validates_tool_identifiers() {
        assert!(is_valid_tool_ident("computer_use", 24));
        assert!(is_valid_tool_ident("ui_tree_2", 38));
        assert!(!is_valid_tool_ident("", 24));
        assert!(!is_valid_tool_ident("1bad", 24));
        assert!(!is_valid_tool_ident("BadCase", 24));
        assert!(!is_valid_tool_ident("bad-dash", 24));
    }

    #[test]
    fn tool_response_roundtrips_confirmation_and_emergency_stop() {
        let confirm = ToolInvokeResponse::confirmation_required(
            "confirmation required",
            ToolConfirmationRequest {
                action_summary: "Press Cmd+Q".into(),
                target_app: Some("Safari".into()),
                risk: ToolRiskLevel::Destructive,
                reason: "Destructive hotkey".into(),
            },
        );
        let raw = serde_json::to_string(&confirm).unwrap();
        let parsed: ToolInvokeResponse = serde_json::from_str(&raw).unwrap();
        assert!(parsed.is_error);
        assert!(!parsed.emergency_stopped);
        assert_eq!(parsed.requires_confirmation.unwrap().risk, ToolRiskLevel::Destructive);

        let stopped = ToolInvokeResponse::emergency_stop("stopped");
        let parsed_stop: ToolInvokeResponse =
            serde_json::from_str(&serde_json::to_string(&stopped).unwrap()).unwrap();
        assert!(parsed_stop.emergency_stopped);
    }
}
