//! LLM client abstraction.
//!
//! Polaris does not bind any role to a specific provider. Each role gets an
//! [`LlmClient`] handle and a model identifier; the underlying transport is
//! supplied by [`genai`] but isolated behind this trait so individual roles
//! can be swapped to mocks, local models, or rule-based stubs.

pub mod chatgpt;
pub mod chatgpt_client;
pub mod genai_client;
pub mod models;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("provider error: {0}")]
    Provider(String),
    #[error("model `{0}` is not configured")]
    UnknownModel(String),
    #[error("response could not be parsed: {0}")]
    Parse(String),
    #[error("request was cancelled")]
    Cancelled,
}

/// Identifier for a specific model. Free-form so roles can target
/// `claude-opus-4-7`, `claude-haiku-4-5`, `gpt-5`, `local/qwen3-32b`, etc.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelId(pub String);

impl ModelId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
}

impl From<&str> for ModelId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRequest {
    pub model: ModelId,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub text: String,
    pub usage: TokenUsage,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

impl TokenUsage {
    pub fn total(&self) -> u32 {
        self.input_tokens + self.output_tokens
    }
}

/// Provider-agnostic chat interface. Single method on purpose: every role
/// either gets a text response or an error, no per-provider extras leak in.
#[async_trait]
pub trait LlmClient: Send + Sync {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError>;
}
