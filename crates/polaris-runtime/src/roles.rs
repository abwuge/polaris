//! Structured model responses.

use serde::de::DeserializeOwned;

use crate::llm::{LlmClient, LlmRequest, Message, ModelId, Role, TokenUsage};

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

pub(crate) async fn ask<T: DeserializeOwned>(
    client: &dyn LlmClient,
    model: &ModelId,
    system: &str,
    payload: serde_json::Value,
) -> RoleResult<T> {
    let response = client
        .complete(LlmRequest {
            context_items: vec![],
            prompt_cache_key: None,
            model: model.clone(),
            system: Some(system.to_owned()),
            messages: vec![Message {
                role: Role::User,
                content: payload.to_string(),
            }],
            temperature: None,
            max_tokens: Some(4096),
        })
        .await
        .map_err(|e| RoleError::new(e.to_string()))?;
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
