//! Structured model responses.

use serde::de::DeserializeOwned;

use crate::llm::{LlmClient, LlmRequest, LlmResponse, Message, ModelId, TokenUsage};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RoleError {
    pub message: String,
    pub usage: TokenUsage,
}

impl RoleError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            usage: TokenUsage::default(),
        }
    }
}

pub type RoleResult<T> = Result<(T, TokenUsage), RoleError>;

pub(crate) async fn ask_messages<T: DeserializeOwned>(
    client: &dyn LlmClient,
    model: &ModelId,
    system: &str,
    prompt_cache_key: Option<String>,
    messages: Vec<Message>,
) -> RoleResult<T> {
    let response = client
        .complete(LlmRequest { replay: None,
            context_items: vec![],
            prompt_cache_key,
            reasoning_effort: None,
            model: model.clone(),
            system: Some(system.to_owned()),
            messages,
            temperature: None,
            max_tokens: Some(4096),
        })
        .await
        .map_err(|e| RoleError::new(e.to_string()))?;
    parse_response(response)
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
        usage: response.usage,
    })?;
    Ok((parsed, response.usage))
}
