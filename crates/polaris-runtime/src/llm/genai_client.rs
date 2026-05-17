//! [`LlmClient`] backed by the [`genai`] crate.

use async_trait::async_trait;
use genai::Client;
use genai::chat::{ChatMessage, ChatOptions, ChatRequest};

use super::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, Role, TokenUsage};

pub struct GenaiClient {
    inner: Client,
}

impl GenaiClient {
    pub fn new() -> Self {
        Self {
            inner: Client::default(),
        }
    }

    pub fn with_client(client: Client) -> Self {
        Self { inner: client }
    }
}

impl Default for GenaiClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl LlmClient for GenaiClient {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let messages: Vec<ChatMessage> = request
            .messages
            .into_iter()
            .map(message_to_genai)
            .collect();

        let mut chat_req = ChatRequest::new(messages);
        if let Some(system) = request.system {
            chat_req = chat_req.with_system(system);
        }

        let mut options = ChatOptions::default().with_capture_usage(true);
        if let Some(temp) = request.temperature {
            options = options.with_temperature(temp as f64);
        }
        if let Some(max) = request.max_tokens {
            options = options.with_max_tokens(max);
        }

        let response = self
            .inner
            .exec_chat(request.model.0.as_str(), chat_req, Some(&options))
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;

        let text = response
            .first_text()
            .ok_or_else(|| LlmError::Parse("response had no text content".into()))?
            .to_string();

        let usage = TokenUsage {
            input_tokens: response.usage.prompt_tokens.unwrap_or(0).max(0) as u32,
            output_tokens: response.usage.completion_tokens.unwrap_or(0).max(0) as u32,
        };

        Ok(LlmResponse { text, usage })
    }
}

fn message_to_genai(m: Message) -> ChatMessage {
    match m.role {
        Role::User => ChatMessage::user(m.content),
        Role::Assistant => ChatMessage::assistant(m.content),
    }
}
