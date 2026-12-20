//! LLM client abstraction.
//!
//! Polaris does not bind any role to a specific provider. Each role gets an
//! [`LlmClient`] handle and a model identifier; the underlying transport is
//! supplied by model plugins through this trait so individual roles
//! can be swapped to mocks, local models, or rule-based stubs.

pub mod models;
pub use polaris_core::ReasoningEffort;

// An uncertain, already-sent inference must not reconnect/reissue on the
// same token reservation. Handshake-only fallback is still safe.
tokio::task_local! { pub static SINGLE_ACCOUNTED_SEND: (); }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FunctionCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

/// Streaming updates during generation. Never forward reasoning content, and
/// only completed `ToolDone` items authorize execution.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum StreamEvent {
    Reasoning,
    Text(String),
    ToolStarted(String),
    ToolDelta(String),
    ToolDone(FunctionCall),
    Retry(String),
}

pub type StreamSink = std::sync::Arc<dyn Fn(StreamEvent) + Send + Sync>;
tokio::task_local! { pub static HTTP_FALLBACK: (); }
tokio::task_local! { pub static STREAM_SINK: StreamSink; }

pub fn stream_event(event: StreamEvent) {
    let _ = STREAM_SINK.try_with(|sink| sink(event));
}

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, serde::Serialize, serde::Deserialize, thiserror::Error)]
pub enum LlmError {
    #[error(
        "模型上下文已满，无法继续压缩；请缩短目标或最近的工具结果，或在设置中选择更大上下文的模型"
    )]
    ContextLength,
    /// A local estimate at the assembled request boundary, before provider dispatch.
    #[error("{}", budget_message(*remaining, *input, *output))]
    TaskBudget {
        remaining: u64,
        /// None means this connection cannot bound the request up front.
        input: Option<u64>,
        output: u32,
        #[serde(default)]
        embedding_tokens: u32,
    },
    #[error("{}", transient_message(*kind, detail.as_deref()))]
    Transient {
        kind: TransientKind,
        retry_after: Option<std::time::Duration>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    #[error("{0}")]
    Provider(String),
    #[error("{0}")]
    Parse(String),
    #[error("模型回复未完整生成，当前操作未执行。")]
    Incomplete { usage: Option<TokenUsage> },
    /// An explicit refusal is terminal, even when the response contains no text.
    #[error("模型服务拒绝了本次请求。")]
    Refused { usage: Option<TokenUsage> },
    /// A streamed function item can already be running. Keep any terminal
    /// metering without authorizing a repair or an automatic retry.
    #[error("收到工具请求后响应异常。请核对执行结果，避免重复操作。")]
    ToolStreamInterrupted { usage: Option<TokenUsage> },
    #[error("模型持续重复输出，已中止本次生成。")]
    Repetition,
}

fn budget_message(remaining: u64, input: Option<u64>, output: u32) -> String {
    match input {
        Some(input) => format!("任务剩余 {remaining} token。本次完整输入需按其已计费用量或保守的请求大小预留 {input}，并为输出预留 {output} token。可通过原件游标读取较小范围。请求尚未发送。"),
        None => "当前连接不支持任务 token 限额。请清空限额或改用支持限额的连接。请求尚未发送。".into(),
    }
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

fn transient_message(kind: TransientKind, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(detail) => format!("模型服务暂时不可用（{kind}：{detail}）"),
        None => format!("模型服务暂时不可用（{kind}）"),
    }
}

impl LlmError {
    /// Tokens reported by a terminal provider event, including unusable answers.
    pub fn reported_usage(&self) -> Option<TokenUsage> {
        match self {
            Self::Incomplete { usage } | Self::Refused { usage }
            | Self::ToolStreamInterrupted { usage } => *usage,
            _ => None,
        }
    }

    pub fn transient(kind: TransientKind) -> Self {
        Self::Transient {
            kind,
            retry_after: None,
            detail: None,
        }
    }

    pub fn transient_detail(kind: TransientKind, detail: impl Into<String>) -> Self {
        Self::Transient {
            kind,
            retry_after: None,
            detail: Some(detail.into()),
        }
    }

    pub fn transient_with_retry(
        kind: TransientKind,
        retry_after: Option<std::time::Duration>,
        detail: Option<String>,
    ) -> Self {
        Self::Transient {
            kind,
            retry_after,
            detail,
        }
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

/// An executable model binding. The strength belongs to the selected model,
/// so cloning it for a second request always carries the same choice.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelId {
    #[serde(rename = "model")]
    pub id: String,
    #[serde(rename = "reasoning_effort")]
    pub effort: polaris_core::ReasoningEffort,
}

impl ModelId {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), effort: Default::default() }
    }

    pub fn with_effort(self, effort: polaris_core::ReasoningEffort) -> Self {
        Self { effort, ..self }
    }
}

impl From<&str> for ModelId {
    fn from(s: &str) -> Self { Self::new(s) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRequest {
    pub tools: Vec<serde_json::Value>,
    /// The immutable native prefix. All other input fields contain only new
    /// items to append when replay is present. Never contains credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<ReplayHistory>,
    pub context_items: Vec<serde_json::Value>,
    pub prompt_cache_key: Option<String>,
    #[serde(flatten)]
    pub model: ModelId,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl LlmRequest {
    pub fn has_images(&self) -> bool {
        fn has_media_value(value: &serde_json::Value) -> bool {
            match value {
                serde_json::Value::Array(items) => items.iter().any(has_media_value),
                serde_json::Value::Object(map) => {
                    matches!(
                        map.get("type").and_then(|v| v.as_str()),
                        Some("input_image" | "image_url" | "computer_screenshot")
                    ) || map.get("content").is_some_and(has_media_value)
                        || map.get("output").is_some_and(has_media_value)
                }
                _ => false,
            }
        }
        self.messages.iter().any(|message| !message.images.is_empty())
            || self.context_items.iter().any(has_media_value)
    }

    pub fn response_input(&self) -> Vec<serde_json::Value> {
        let mut input = Vec::new();
        if let Some(system) = &self.system {
            input.push(serde_json::json!({"role":"developer", "content":system}));
        }
        input.extend(self.context_items.iter().cloned());
        input.extend(self.messages.iter().map(|message| {
            let role = match message.role { Role::User => "user", Role::Assistant => "assistant", Role::Developer => "developer" };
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

/// Complete provider input through a successful response. The transport is
/// free to use a live response ID only when this exact prefix is available.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayHistory {
    pub scope: String,
    pub parameters: serde_json::Value,
    pub input: Vec<serde_json::Value>,
    /// Length of the actual request, before its completed output was appended.
    pub sent_len: usize,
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
    Developer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub tool_calls: Vec<FunctionCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<ReplayHistory>,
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

    pub fn add(&mut self, usage: Self) {
        // One event carries just one cache count. A partial sum would
        // misclassify input without a cache breakdown as uncached.
        let current = self.cached_input_tokens.map(|n| n.min(self.input_tokens));
        let incoming = usage.cached_input_tokens.map(|n| n.min(usage.input_tokens));
        self.cached_input_tokens = match (self.input_tokens, usage.input_tokens) {
            (0, 0) => current.or(incoming),
            (0, _) => incoming,
            (_, 0) => current,
            _ => current.zip(incoming).map(|(a, b)| a.saturating_add(b)),
        };
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.embedding_tokens = self.embedding_tokens.saturating_add(usage.embedding_tokens);
    }
}

/// An isolated native image-generation operation, not a text completion or
/// a shell command. The provider chooses the actual image model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageGenerationRequest {
    #[serde(flatten)]
    pub model: ModelId,
    pub prompt: String,
    pub size: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedImage {
    /// Base64 PNG. Do not append these bytes to the conversational context.
    pub data: String,
    pub usage: TokenUsage,
}

/// Provider-agnostic model interface. Providers can keep transport state for
/// the lifetime of one executor without exposing it to the runtime.
#[async_trait]
pub trait LlmClient: Send + Sync {
    /// Protocol hint for opaque model names. Tool and replay support are
    /// determined separately by their capability methods.
    fn provider_protocol(&self) -> Option<&str> { None }

    /// Whole assignments use this capability exclusively.
    fn agent(&self) -> Option<&dyn crate::agent::AgentClient> { None }
    /// Accepts function definitions and returns native calls with replayable IDs.
    fn supports_native_tools(&self) -> bool { false }
    /// Process-local identity of a binding, including the endpoint and credential.
    fn execution_identity(&self) -> Option<u64> {
        None
    }

    fn execution_session(&self) -> Option<std::sync::Arc<dyn LlmClient>> {
        None
    }

    /// Select remote compaction only when the provider's model policy requires it.
    fn uses_remote_compaction(&self, _model: &ModelId) -> bool { false }

    /// Whether this binding implements the native image operation. The
    /// provider may still reject a particular account or model at execution.
    fn supports_image_generation(&self) -> bool { false }

    async fn generate_image(&self, _request: ImageGenerationRequest) -> Result<GeneratedImage, LlmError> {
        Err(LlmError::Provider("当前连接未提供原生图像生成工具".into()))
    }

    /// An in-process implementation must issue at most one paid request in
    /// SINGLE_ACCOUNTED_SEND scope. An RPC bridge must negotiate this with its worker.
    fn supports_single_dispatch(&self) -> bool { true }
    /// Optional provider-specific preflight for the effective input. Return a
    /// conservative token allowance including transport framing, or None when
    /// the binding has no trusted count. No generation may be issued here.
    async fn input_token_bound(&self, _request: &LlmRequest) -> Option<u64> { None }

    /// A provider exposing a deterministic ceiling can allow concurrent use of
    /// a finite task budget even without a model discovery inventory.
    fn output_token_ceiling(&self, _model: &ModelId) -> Option<u32> { None }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError>;
    /// Compact the exact native window in request.replay, using its original
    /// model/connection/cache identity. Return the complete canonical window.
    async fn compact(&self, _request: LlmRequest) -> Result<CompactResponse, LlmError> {
        Err(LlmError::Provider("当前模型连接不支持远程上下文压缩".into()))
    }
}

#[cfg(test)]
mod usage_tests {
    use super::TokenUsage;

    fn input(input_tokens: u32, cached_input_tokens: Option<u32>) -> TokenUsage {
        TokenUsage {
            input_tokens,
            cached_input_tokens,
            ..Default::default()
        }
    }

    #[test]
    fn missing_cache_details_for_any_input_keep_the_aggregate_unknown() {
        let known = input(80, Some(50));
        let unknown = input(100, None);
        for (mut total, next) in [(known, unknown), (unknown, known)] {
            total.add(next);
            assert_eq!(total.input_tokens, 180);
            assert_eq!(total.cached_input_tokens, None);
            total.add(input(10, Some(0)));
            assert_eq!(total.cached_input_tokens, None);
        }
    }

    #[test]
    fn output_and_embedding_usage_do_not_change_cache_coverage() {
        let mut total = TokenUsage::default();
        total.add(TokenUsage {
            output_tokens: 5,
            ..Default::default()
        });
        total.add(input(80, Some(50)));
        total.add(TokenUsage {
            embedding_tokens: 7,
            ..Default::default()
        });
        total.add(input(0, Some(100)));
        assert_eq!(total.cached_input_tokens, Some(50));
        assert_eq!(total.total(), 92);
        let mut unknown = input(80, None);
        unknown.add(input(0, Some(0)));
        assert_eq!(unknown.cached_input_tokens, None);
    }

    #[test]
    fn cache_is_clamped_to_each_input_before_summing() {
        let mut total = input(10, Some(100));
        total.add(input(20, Some(0)));
        total.add(input(5, Some(50)));
        assert_eq!(total.cached_input_tokens, Some(15));
        total.add(input(u32::MAX, Some(u32::MAX)));
        assert_eq!(total.input_tokens, u32::MAX);
        assert_eq!(total.cached_input_tokens, Some(u32::MAX));
    }
}

#[cfg(test)]
mod effort_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inference_messages_require_a_concrete_effort_even_over_plugin_ipc() {
        let mut text = json!({
            "model": "vendor-max", "tools": [], "messages": [], "context_items": []
        });
        let mut image = json!({"model": "vendor-max", "prompt": "a pear", "size": "auto"});
        assert!(serde_json::from_value::<LlmRequest>(text.clone()).is_err());
        assert!(serde_json::from_value::<ImageGenerationRequest>(image.clone()).is_err());
        for bad in [json!(null), json!(""), json!(" "), json!(" low"), json!("high\n"), json!(1)] {
            text["reasoning_effort"] = bad.clone();
            image["reasoning_effort"] = bad;
            assert!(serde_json::from_value::<LlmRequest>(text.clone()).is_err());
            assert!(serde_json::from_value::<ImageGenerationRequest>(image.clone()).is_err());
        }
        text["reasoning_effort"] = json!("vendor-ultra");
        image["reasoning_effort"] = json!("vendor-ultra");
        let request: LlmRequest = serde_json::from_value(text).unwrap();
        let generation: ImageGenerationRequest = serde_json::from_value(image).unwrap();
        assert_eq!(request.model, generation.model);
        for data in [serde_json::to_value(request).unwrap(), serde_json::to_value(generation).unwrap()] {
            assert_eq!(data["reasoning_effort"], "vendor-ultra");
            assert_eq!(data["model"], "vendor-max");
        }
    }
}
