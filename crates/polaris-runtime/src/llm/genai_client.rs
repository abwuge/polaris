//! [`LlmClient`] backed by the [`genai`] crate, configured per provider.
//!
//! Multiple [`ProviderProfile`]s can co-exist; each role picks one by id,
//! and the matching `GenaiClient` is built lazily. Custom endpoints and
//! API keys flow through `ServiceTargetResolver` so OpenAI Responses,
//! OpenAI-compatible Chat Completions gateways, self-hosted Ollama, vLLM,
//! llama.cpp, OpenRouter, etc. just work.

use async_trait::async_trait;
use futures_util::StreamExt;
use genai::adapter::AdapterKind;
use genai::chat::{ChatMessage, ChatOptions, ChatRequest, ChatStreamEvent};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::Client;
use genai::{ModelIden, ServiceTarget};

use crate::settings::{load_api_key, Protocol, ProviderProfile};

use super::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, Role, TokenUsage};

pub struct GenaiClient {
    inner: Client,
    /// Optional override for the model name passed to genai. When set, the
    /// caller's `LlmRequest::model` is replaced before dispatch (used so
    /// the role's free-form model id can be remapped to whatever the
    /// provider actually accepts).
    forced_model: Option<String>,
}

impl GenaiClient {
    pub fn new() -> Self {
        Self {
            inner: Client::default(),
            forced_model: None,
        }
    }

    pub fn with_client(client: Client) -> Self {
        Self {
            inner: client,
            forced_model: None,
        }
    }

    /// Build a client wired to a [`ProviderProfile`]. Looks up the API key
    /// in the private credential file by the profile id.
    pub fn from_profile(profile: &ProviderProfile) -> Result<Self, LlmError> {
        let key = load_api_key(&profile.id)
            .map_err(|e| LlmError::Provider(format!("credential store: {e}")))?
            .unwrap_or_default();

        Self::from_profile_with_key(profile, key)
    }

    /// Supply a credential in memory, e.g. for a bounded smoke test.
    pub fn from_profile_with_key(profile: &ProviderProfile, key: String) -> Result<Self, LlmError> {
        let endpoint_owned: Option<String> = if profile.endpoint.trim().is_empty() {
            None
        } else {
            // Endpoint::from_owned wants a path with trailing slash for some
            // adapters; normalise here once.
            let mut e = profile.endpoint.trim().to_string();
            if !e.ends_with('/') {
                e.push('/');
            }
            Some(e)
        };

        let adapter = adapter_for(profile.protocol);

        let resolver_owned_endpoint = endpoint_owned.clone();
        let resolver_key = key.clone();
        let resolver = ServiceTargetResolver::from_resolver_fn(
            move |target: ServiceTarget| -> Result<ServiceTarget, genai::resolver::Error> {
                let model = ModelIden::new(adapter, target.model.model_name);
                let endpoint = match &resolver_owned_endpoint {
                    Some(e) => Endpoint::from_owned(e.clone()),
                    None => target.endpoint,
                };
                let auth = if resolver_key.is_empty() {
                    target.auth
                } else {
                    AuthData::from_single(resolver_key.clone())
                };
                Ok(ServiceTarget {
                    endpoint,
                    auth,
                    model,
                })
            },
        );

        let client = Client::builder()
            .with_service_target_resolver(resolver)
            .build();

        Ok(Self {
            inner: client,
            forced_model: None,
        })
    }

    pub fn with_forced_model(mut self, model: String) -> Self {
        self.forced_model = Some(model);
        self
    }
}

impl Default for GenaiClient {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn adapter_for(p: Protocol) -> AdapterKind {
    match p {
        Protocol::Anthropic => AdapterKind::Anthropic,
        Protocol::OpenAi => AdapterKind::OpenAIResp,
        Protocol::OpenAiCc => AdapterKind::OpenAI,
        Protocol::Gemini => AdapterKind::Gemini,
        Protocol::Ollama => AdapterKind::Ollama,
        Protocol::Xai => AdapterKind::Xai,
        Protocol::DeepSeek => AdapterKind::DeepSeek,
    }
}

#[async_trait]
impl LlmClient for GenaiClient {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let messages: Vec<ChatMessage> =
            request.messages.into_iter().map(message_to_genai).collect();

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

        let model = self
            .forced_model
            .as_deref()
            .unwrap_or(request.model.0.as_str());
        let response = self
            .inner
            .exec_chat_stream(model, chat_req, Some(&options))
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        let mut stream = response.stream;
        let mut text = String::new();
        let mut usage = TokenUsage::default();
        let mut ended = false;
        while let Some(event) = stream.next().await {
            match event.map_err(|e| LlmError::Provider(e.to_string()))? {
                ChatStreamEvent::Chunk(chunk) => text.push_str(&chunk.content),
                ChatStreamEvent::End(end) => {
                    if !matches!(
                        end.captured_stop_reason,
                        Some(
                            genai::chat::StopReason::Completed(_)
                                | genai::chat::StopReason::StopSequence(_)
                        )
                    ) {
                        return Err(LlmError::Parse("response generation was incomplete".into()));
                    }
                    ended = true;
                    if let Some(captured) = end.captured_usage {
                        usage = TokenUsage {
                            input_tokens: captured.prompt_tokens.unwrap_or(0).max(0) as u32,
                            output_tokens: captured.completion_tokens.unwrap_or(0).max(0) as u32,
                        };
                    }
                }
                _ => {}
            }
        }
        if !ended {
            return Err(LlmError::Parse(
                "response stream ended before completion".into(),
            ));
        }
        if text.trim().is_empty() {
            return Err(LlmError::Parse("response had no text content".into()));
        }

        Ok(LlmResponse { text, usage })
    }
}

fn message_to_genai(m: Message) -> ChatMessage {
    match m.role {
        Role::User => ChatMessage::user(m.content),
        Role::Assistant => ChatMessage::assistant(m.content),
    }
}

#[cfg(test)]
mod tests {
    use super::adapter_for;
    use crate::settings::Protocol;
    use genai::adapter::AdapterKind;

    #[test]
    fn openai_protocol_uses_responses_api() {
        assert_eq!(adapter_for(Protocol::OpenAi), AdapterKind::OpenAIResp);
    }

    #[test]
    fn openai_cc_protocol_uses_chat_completions() {
        assert_eq!(adapter_for(Protocol::OpenAiCc), AdapterKind::OpenAI);
    }
}
