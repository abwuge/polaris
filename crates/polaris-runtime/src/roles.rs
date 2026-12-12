//! Structured model responses.

use serde::de::DeserializeOwned;

use crate::llm::{ LlmRequest, LlmResponse, Message, ModelId, TokenUsage};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RoleError {
    pub message: String,
    pub(crate) budget_blocked: bool,
    pub usage: TokenUsage,
}

impl RoleError {
    pub(crate) fn from_model(error: crate::llm::LlmError, mut usage: TokenUsage) -> Self {
        if let crate::llm::LlmError::Incomplete { usage: Some(billed) } = &error { usage.add(*billed); }
        Self { budget_blocked: matches!(error, crate::llm::LlmError::TaskBudget { .. }), message: error.to_string(), usage }
    }

    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            budget_blocked: false,
            usage: TokenUsage::default(),
        }
    }
}

pub type RoleResult<T> = Result<(T, TokenUsage), RoleError>;

pub(crate) fn message_request(
    model: &ModelId,
    system: &str,
    prompt_cache_key: Option<String>,
    messages: Vec<Message>,
) -> LlmRequest {
    LlmRequest { tools: vec![],
            replay: None,
            context_items: vec![],
            prompt_cache_key,
            reasoning_effort: None,
            model: model.clone(),
            system: Some(system.to_owned()),
            messages,
            temperature: None,
            max_tokens: None,
    }
}

pub(crate) fn parse_response<T: DeserializeOwned>(response: LlmResponse) -> RoleResult<T> {
    // Some compatible gateways wrap JSON in a Markdown code block.
    let raw = response.text.trim();
    let raw = raw
        .strip_prefix("```json")
        .or_else(|| raw.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(raw)
        .trim();
    let parsed = serde_json::from_str(raw).map_err(|e| RoleError {
        message: format!("invalid role response: {e}"),
        budget_blocked: false,
        usage: response.usage,
    })?;
    Ok((parsed, response.usage))
}
