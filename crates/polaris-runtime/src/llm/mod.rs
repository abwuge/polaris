//! LLM client abstraction.
//!
//! Polaris does not bind any role to a specific provider. Each role gets an
//! [`LlmClient`] handle and a model identifier; the underlying transport is
//! supplied by model plugins through this trait so individual roles
//! can be swapped to mocks, local models, or rule-based stubs.

pub mod models;
pub(crate) mod retry;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, serde::Serialize, serde::Deserialize, thiserror::Error)]
pub enum LlmError {
    #[error(
        "模型上下文已满，无法继续压缩；请缩短目标或最近的工具结果，或在设置中选择更大上下文的模型"
    )]
    ContextLength,
    #[error("模型服务暂时不可用（{kind}）")]
    Transient {
        kind: TransientKind,
        retry_after: Option<std::time::Duration>,
    },
    #[error("{0}")]
    Provider(String),
    #[error("{0}")]
    Parse(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum TransientKind {
    #[error("连接中断")]
    Connection,
    #[error("请求超时")]
    Timeout,
    #[error("响应流中断")]
    InterruptedStream,
    #[error("HTTP {0}")]
    Http(u16),
    #[error("上游服务繁忙")]
    Upstream,
}

impl LlmError {
    pub fn transient(kind: TransientKind) -> Self {
        Self::Transient { kind, retry_after: None }
    }
}

pub fn context_length_error(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "prompt too long",
        "input token count exceeds",
        "exceeds the context window",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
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

    pub fn is_gpt(&self) -> bool {
        self.0
            .rsplit('/')
            .next()
            .unwrap_or(&self.0)
            .to_ascii_lowercase()
            .starts_with("gpt-")
    }
}

impl From<&str> for ModelId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRequest {
    pub context_items: Vec<serde_json::Value>,
    pub prompt_cache_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<polaris_core::ReasoningEffort>,
    pub model: ModelId,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl LlmRequest {
    pub fn has_images(&self) -> bool {
        self.messages.iter().any(|message| !message.images.is_empty())
    }

    pub fn response_input(&self) -> Vec<serde_json::Value> {
        let mut input = Vec::new();
        if let Some(system) = &self.system {
            input.push(serde_json::json!({"role":"developer", "content":system}));
        }
        input.extend(self.context_items.iter().cloned());
        input.extend(self.messages.iter().map(|message| {
            let role = match message.role { Role::User => "user", Role::Assistant => "assistant" };
            if message.images.is_empty() {
                return serde_json::json!({"role":role, "content":message.content});
            }
            let mut parts = Vec::new();
            if !message.content.is_empty() {
                parts.push(serde_json::json!({"type":"input_text", "text":message.content}));
            }
            parts.extend(message.images.iter().map(|image| {
                serde_json::json!({"type":"input_image", "image_url":image.data_url(), "detail":"auto"})
            }));
            serde_json::json!({"role":role, "content":parts})
        }));
        input
    }
}

/// Timeline of messages added by a request wrapper between execution steps.
#[derive(Default)]
pub(crate) struct PromptHistory {
    context_items: Vec<serde_json::Value>,
    base_len: usize,
    first_message: Option<String>,
    entries: Vec<(usize, Message)>,
}

impl PromptHistory {
    pub(crate) fn needs_reset(&self, request: &LlmRequest) -> bool {
        self.context_items != request.context_items
            || request.messages.len() < self.base_len
            || self.first_message.as_deref()
                != request
                    .messages
                    .first()
                    .map(|message| message.content.as_str())
    }

    pub(crate) fn record(&mut self, request: &LlmRequest, content: String) {
        self.record_images(request, content, Vec::new());
    }

    pub(crate) fn record_images(&mut self, request: &LlmRequest, content: String, images: Vec<polaris_core::ImageAttachment>) {
        self.entries.push((
            request.messages.len(),
            Message {
                role: Role::User,
                content,
                images,
            },
        ));
    }

    pub(crate) fn apply(&mut self, request: &mut LlmRequest) {
        if self.context_items != request.context_items {
            self.context_items.clone_from(&request.context_items);
        }
        self.base_len = request.messages.len();
        let first_message = request
            .messages
            .first()
            .map(|message| message.content.as_str());
        if self.first_message.as_deref() != first_message {
            self.first_message = first_message.map(str::to_owned);
        }
        if self.entries.is_empty() {
            return;
        }

        let mut base = std::mem::take(&mut request.messages).into_iter();
        let mut start = 0;
        request.messages.reserve(self.base_len + self.entries.len());
        for (end, entry) in &self.entries {
            request.messages.extend(base.by_ref().take(end - start));
            request.messages.push(entry.clone());
            start = *end;
        }
        request.messages.extend(base);
    }
}

#[derive(Serialize, Deserialize)]
pub struct CompactResponse {
    pub output: Vec<serde_json::Value>,
    pub usage: TokenUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<polaris_core::ImageAttachment>,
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
    pub cached_input_tokens: Option<u32>,
    pub embedding_tokens: u32,
}

impl TokenUsage {
    pub fn total(&self) -> u32 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.embedding_tokens)
    }

    pub(crate) fn add(&mut self, usage: Self) {
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.embedding_tokens = self.embedding_tokens.saturating_add(usage.embedding_tokens);
        if let Some(cached) = usage.cached_input_tokens {
            self.cached_input_tokens =
                Some(self.cached_input_tokens.unwrap_or(0).saturating_add(cached));
        }
    }
}

/// Provider-agnostic model interface. Providers can keep transport state for
/// the lifetime of one executor without exposing it to the runtime.
#[async_trait]
pub trait LlmClient: Send + Sync {
    /// Process-local identity of a binding, including the endpoint and credential.
    fn execution_identity(&self) -> Option<u64> {
        None
    }

    fn execution_session(&self) -> Option<std::sync::Arc<dyn LlmClient>> {
        None
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError>;
    async fn compact(&self, _request: LlmRequest) -> Result<CompactResponse, LlmError> {
        Err(LlmError::Provider("GPT 远程压缩需要 Responses 接口；请在模型设置中选择 OpenAI Responses，并确认网关支持 /responses/compact".into()))
    }
}
