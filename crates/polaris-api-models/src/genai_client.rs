//! [`LlmClient`] backed by the [`genai`] crate, configured per provider.
//!
//! Multiple [`ProviderProfile`]s can co-exist; each role picks one by id,
//! and the matching `GenaiClient` is built lazily. Custom endpoints and
//! API keys flow through `ServiceTargetResolver` so OpenAI Responses,
//! OpenAI-compatible Chat Completions gateways, self-hosted Ollama, vLLM,
//! llama.cpp, OpenRouter, etc. just work.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::LazyLock;

static EXECUTION_IDENTITIES: LazyLock<RandomState> = LazyLock::new(RandomState::new);

use async_trait::async_trait;
use futures_util::StreamExt;
use genai::adapter::AdapterKind;
use genai::chat::{ChatMessage, ChatOptions, ChatRequest, ChatStreamEvent, ContentPart, MessageContent};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::Client;
use genai::{ModelIden, ServiceTarget};

use polaris_plugin_sdk::credentials::{load_api_key, read_credential, write_credential};
use polaris_core::ProviderProfile;

use super::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, Role, TokenUsage, TransientKind};

pub struct GenaiClient {
    inner: Client,
    bounded: Client,
    protocol: String,
    execution_identity: u64,
    replay_scope: String,
    http: reqwest::Client,
    responses_session: Option<tokio::sync::Mutex<polaris_responses::responses_ws::Session>>,
}

impl GenaiClient {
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

        let adapter = adapter_for(&profile.protocol)?;
        let execution_identity = EXECUTION_IDENTITIES.hash_one((
            &profile.id, &profile.protocol, &endpoint_owned, &key,
        ));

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

        let bounded = Client::builder().with_service_target_resolver(resolver.clone())
            .with_reqwest(polaris_responses::single_attempt_http().clone()).build();
        let client = Client::builder()
            .with_service_target_resolver(resolver)
            .with_web_config(genai::WebConfig {
                connect_timeout: Some(std::time::Duration::from_secs(15)),
                read_timeout: Some(std::time::Duration::from_secs(300)),
                ..Default::default()
            })
            .build();

        Ok(Self {
            inner: client, bounded,
            protocol: profile.protocol.clone(),
            execution_identity,
            replay_scope: profile.id.clone(),
            http: polaris_responses::http_client(),
            responses_session: None,
        })
    }
}

pub(crate) fn adapter_for(p: &str) -> Result<AdapterKind, LlmError> {
    Ok(match p {
        "anthropic" => AdapterKind::Anthropic,
        "openai" => AdapterKind::OpenAIResp,
        "openai_cc" => AdapterKind::OpenAI,
        "gemini" => AdapterKind::Gemini,
        "ollama" => AdapterKind::Ollama,
        "xai" => AdapterKind::Xai,
        "deepseek" => AdapterKind::DeepSeek,
        _ => return Err(LlmError::Provider("不支持此 API 连接方式".into())),
    })
}

#[async_trait]
impl LlmClient for GenaiClient {
    fn supports_image_generation(&self) -> bool { self.protocol == "openai" }

    async fn generate_image(&self, request: polaris_plugin_sdk::llm::ImageGenerationRequest)
        -> Result<polaris_plugin_sdk::llm::GeneratedImage, LlmError> {
        if !self.supports_image_generation() {
            return Err(LlmError::Provider("当前协议没有原生图像生成工具".into()));
        }
        let target = self.inner.resolve_service_target(ModelIden::new(
            AdapterKind::OpenAIResp, request.model.0.clone(),
        )).await.map_err(provider_error)?;
        let token = target.auth.single_key_value().ok();
        polaris_responses::image_generation::generate(&self.http, target.endpoint.base_url(),
            token.as_deref(), request, None).await
    }

    fn uses_remote_compaction(&self, model: &polaris_plugin_sdk::llm::ModelId) -> bool {
        // A GPT model name does not make a Chat Completions endpoint support
        // Responses compaction. Require the actual transport capability.
        self.protocol == "openai"
            && model.0.rsplit('/').next().unwrap_or(&model.0).to_ascii_lowercase().starts_with("gpt-")
    }
    fn execution_identity(&self) -> Option<u64> {
        (self.protocol == "openai").then_some(self.execution_identity)
    }

    fn execution_session(&self) -> Option<std::sync::Arc<dyn LlmClient>> {
        (self.protocol == "openai").then(|| {
            std::sync::Arc::new(Self {
                inner: self.inner.clone(), bounded: self.bounded.clone(),
                protocol: self.protocol.clone(),
                execution_identity: self.execution_identity,
                replay_scope: self.replay_scope.clone(),
                http: self.http.clone(),
                responses_session: Some(Default::default()),
            }) as std::sync::Arc<dyn LlmClient>
        })
    }

    async fn compact(&self, request: LlmRequest) -> Result<super::CompactResponse, LlmError> {
        if self.protocol != "openai" {
            return Err(LlmError::Provider(
                "GPT 远程压缩需要 OpenAI Responses 协议；请修改模型设置".into(),
            ));
        }
        let target = self
            .inner
            .resolve_service_target(ModelIden::new(
                AdapterKind::OpenAIResp,
                request.model.0.clone(),
            ))
            .await
            .map_err(provider_error)?;
        let token = target.auth.single_key_value().unwrap_or_default();
        polaris_responses::remote_compaction::compact(
            &self.http,
            target.endpoint.base_url(),
            &token,
            &self.replay_scope,
            request,
            None,
        )
        .await
    }
    async fn input_token_bound(&self, request: &LlmRequest) -> Option<u64> {
        if self.protocol != "openai" { return None; }
        let target = self.inner.resolve_service_target(ModelIden::new(AdapterKind::OpenAIResp, request.model.0.clone())).await.ok()?;
        let token = target.auth.single_key_value().ok();
        polaris_responses::responses::input_token_bound(&self.http, target.endpoint.base_url(), token.as_deref(), &self.replay_scope, request).await
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if self.protocol == "openai" {
            let target = self
                .inner
                .resolve_service_target(ModelIden::new(
                    AdapterKind::OpenAIResp,
                    request.model.0.clone(),
                ))
                .await
                .map_err(provider_error)?;
            let endpoint = target.endpoint.base_url();
            let token = target.auth.single_key_value().ok();
            if let Some(session) = &self.responses_session {
                return session
                    .lock()
                    .await
                    .complete(&self.http, endpoint, token.as_deref(), &self.replay_scope, request, None)
                    .await;
            }
            return polaris_responses::responses::complete(&self.http, endpoint, token.as_deref(), &self.replay_scope, request, None)
                .await;
        }
        if !request.context_items.is_empty() {
            return Err(LlmError::Provider(
                "加密压缩上下文需要 Responses 协议".into(),
            ));
        }
        let has_images = request.has_images();
        if has_images && !matches!(self.protocol.as_str(), "openai_cc" | "anthropic" | "gemini" | "ollama" | "xai") {
            return Err(LlmError::Provider(
                "此 API 连接方式不支持图片输入；请改用支持视觉的模型连接或移除图片".into(),
            ));
        }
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

        let model = request.model.0.as_str();
        let client = if polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.try_with(|_|()).is_ok() {
            &self.bounded
        } else { &self.inner };
        let response = client.exec_chat_stream(model, chat_req, Some(&options))
            .await
            .map_err(|error| visual_provider_error(error, has_images))?;
        let mut stream = response.stream;
        let mut text = String::new();
        let mut usage = TokenUsage::default();
        let mut ended = false;
        while let Some(event) = stream.next().await {
            match event.map_err(|error| visual_provider_error(error, has_images))? {
                ChatStreamEvent::Chunk(chunk) => text.push_str(&chunk.content),
                ChatStreamEvent::End(end) => {
                    if !matches!(
                        end.captured_stop_reason,
                        Some(
                            genai::chat::StopReason::Completed(_)
                                | genai::chat::StopReason::StopSequence(_)
                        )
                    ) {
                        return Err(LlmError::Parse("模型生成未完成，请重试".into()));
                    }
                    ended = true;
                    if let Some(captured) = end.captured_usage {
                        usage = TokenUsage {
                            input_tokens: captured.prompt_tokens.unwrap_or(0).max(0) as u32,
                            output_tokens: captured.completion_tokens.unwrap_or(0).max(0) as u32,
                            cached_input_tokens: captured
                                .prompt_tokens_details
                                .and_then(|details| details.cached_tokens)
                                .and_then(|tokens| u32::try_from(tokens).ok()),
                            ..TokenUsage::default()
                        };
                    }
                }
                _ => {}
            }
        }
        if !ended {
            return Err(LlmError::transient(TransientKind::InterruptedStream));
        }
        if text.trim().is_empty() {
            return Err(LlmError::Parse("模型未返回文本，请重试".into()));
        }

        Ok(LlmResponse { replay: None, text, usage })
    }
}

fn message_to_genai(m: Message) -> ChatMessage {
    match m.role {
        Role::User if !m.images.is_empty() => {
            let mut parts = Vec::new();
            if !m.content.is_empty() {
                parts.push(ContentPart::from_text(m.content));
            }
            parts.extend(m.images.into_iter().map(|image| {
                ContentPart::from_binary_base64(image.mime.as_str(), image.data, None)
            }));
            ChatMessage::user(MessageContent::from_parts(parts))
        }
        Role::User => ChatMessage::user(m.content),
        Role::Assistant => ChatMessage::assistant(m.content),
        Role::Developer => ChatMessage::system(m.content),
    }
}

fn visual_provider_error(error: genai::Error, has_images: bool) -> LlmError {
    let error = provider_error(error);
    match error {
        LlmError::Provider(detail) if has_images => LlmError::Provider(format!(
            "{detail}；请确认当前模型及连接支持图片输入，或移除图片后重试"
        )),
        error => error,
    }
}

fn classify_genai_error(error: &genai::Error) -> Option<LlmError> {
    use genai::{webc, Error};
    use polaris_responses::transport_error as transport;

    match error {
        Error::HttpError { status, body, .. } => transport::http(status.as_u16(), body, None),
        Error::WebAdapterCall { webc_error, .. } | Error::WebModelCall { webc_error, .. } => {
            match webc_error {
                webc::Error::ResponseFailedStatus { status, body, headers } => {
                    transport::http(status.as_u16(), body, transport::retry_after(headers))
                }
                webc::Error::Reqwest(error) => transport::network(error),
                _ => None,
            }
        }
        Error::ChatResponse { body, .. } => {
            if super::context_length_error(&body.to_string()) {
                Some(LlmError::ContextLength)
            } else {
                transport::event(body.get("error").unwrap_or(body))
            }
        }
        Error::WebStream { error, .. } => {
            if let Some(inner) = error.downcast_ref::<Error>() {
                classify_genai_error(inner)
            } else {
                error.downcast_ref::<reqwest::Error>().and_then(transport::network)
            }
        }
        _ => None,
    }
}

fn provider_error(error: genai::Error) -> LlmError {
    use genai::{webc, Error};
    if let Some(classified) = classify_genai_error(&error) {
        return classified;
    }
    let message = match error {
        Error::RequiresApiKey { .. } | Error::NoAuthData { .. } | Error::NoAuthResolver { .. } => {
            "请在设置中填写 API Key".into()
        }
        Error::HttpError { status, .. } => polaris_responses::http_error(status.as_u16()),
        Error::WebAdapterCall { webc_error, .. } | Error::WebModelCall { webc_error, .. } => {
            match webc_error {
                webc::Error::ResponseFailedStatus { status, .. } => {
                    polaris_responses::http_error(status.as_u16())
                }
                webc::Error::Reqwest(error) if error.is_timeout() => "模型请求超时，请重试".into(),
                webc::Error::Reqwest(error) if error.is_connect() => {
                    "无法连接模型接口，请检查服务地址".into()
                }
                _ => "模型接口返回的内容无法解析，请检查协议和服务地址".into(),
            }
        }
        Error::WebStream { error, .. } => {
            if let Some(Error::HttpError { status, .. }) = error.downcast_ref::<Error>() {
                polaris_responses::http_error(status.as_u16())
            } else if let Some(error) = error.downcast_ref::<reqwest::Error>() {
                if error.is_connect() {
                    "无法连接模型接口，请检查服务地址".into()
                } else if error.is_timeout() {
                    "模型请求超时，请重试".into()
                } else {
                    "模型响应流中断，请重试".into()
                }
            } else {
                "模型响应流中断，请重试".into()
            }
        }
        Error::StreamParse { .. } | Error::ChatResponseGeneration { .. } => {
            "模型响应格式错误，请检查协议和模型".into()
        }
        Error::NoChatResponse { .. } => "模型未返回内容，请重试".into(),
        _ => "模型请求失败，请检查接口、协议和模型".into(),
    };
    LlmError::Provider(message)
}

pub(crate) struct ApiProvider {
    pub credentials: PathBuf,
}

impl ApiProvider {
    fn key(&self, profile: &ProviderProfile) -> anyhow::Result<Option<String>> {
        read_credential(&self.credentials, &profile.id).map_err(anyhow::Error::msg)
    }

    fn configured_client(&self, profile: &ProviderProfile) -> anyhow::Result<GenaiClient> {
        Ok(GenaiClient::from_profile_with_key(
            profile,
            self.key(profile)?.unwrap_or_default(),
        )?)
    }
}

#[async_trait]
impl polaris_plugin_sdk::llm::models::ModelProvider for ApiProvider {
    fn protocols(&self) -> Vec<&str> {
        vec![
            "openai",
            "openai_cc",
            "anthropic",
            "gemini",
            "ollama",
            "xai",
            "deepseek",
        ]
    }

    async fn client(
        &self,
        profile: &ProviderProfile,
    ) -> anyhow::Result<std::sync::Arc<dyn LlmClient>> {
        Ok(std::sync::Arc::new(self.configured_client(profile)?))
    }

    fn has_api_key(&self, profile: &ProviderProfile) -> anyhow::Result<bool> {
        Ok(self.key(profile)?.is_some())
    }

    fn set_api_key(&self, profile: &ProviderProfile, key: &str) -> anyhow::Result<()> {
        write_credential(&self.credentials, &profile.id, key).map_err(anyhow::Error::msg)
    }

    fn cost_description(&self, profile: &ProviderProfile) -> String {
        if profile.protocol == "ollama" {
            "local inference; no remote token charge".into()
        } else {
            "API; price depends on the configured gateway".into()
        }
    }

    async fn models(
        &self,
        profile: &ProviderProfile,
    ) -> anyhow::Result<Vec<polaris_core::ModelOption>> {
        let client = self.configured_client(profile)?;
        let adapter = adapter_for(&profile.protocol)?;
        let target = client
            .inner
            .resolve_service_target(ModelIden::new(adapter, ""))
            .await
            .map_err(|_| anyhow::anyhow!("无法读取模型服务的连接配置"))?;
        // Discovery uses the same resolved endpoint and credentials as inference.
        let base = target.endpoint.base_url().trim_end_matches('/');
        let key = target.auth.single_key_value().ok();
        let mut request = client
            .http
            .get(format!(
                "{base}/{}",
                if profile.protocol == "ollama" {
                    "api/tags"
                } else {
                    "models"
                }
            ))
            .timeout(std::time::Duration::from_secs(10));
        if let Some(key) = key {
            request = match profile.protocol.as_str() {
                "anthropic" => request
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01"),
                "gemini" => request.header("x-goog-api-key", key),
                _ => request.bearer_auth(key),
            };
        }
        let data: serde_json::Value =
            async { request.send().await?.error_for_status()?.json().await }
                .await
                .map_err(|_| anyhow::anyhow!("无法读取模型列表，请检查连接或填写模型名称"))?;
        let (list, field) = match profile.protocol.as_str() {
            "ollama" | "gemini" => ("models", "name"),
            _ => ("data", "id"),
        };
        let models = data[list]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("模型列表格式无法识别"))?;
        let mut result = Vec::new();
        for item in models {
            if profile.protocol == "gemini"
                && !item["supportedGenerationMethods"]
                    .as_array()
                    .is_some_and(|methods| methods.iter().any(|method| method == "generateContent"))
            {
                continue;
            }
            let Some(name) = item[field].as_str() else {
                continue;
            };
            let id = name.strip_prefix("models/").unwrap_or(name);
            if id.is_empty()
                || [
                    "text-embedding",
                    "whisper",
                    "tts",
                    "dall-e",
                    "gpt-image",
                    "omni-moderation",
                ]
                .iter()
                .any(|prefix| id.starts_with(prefix))
                || ["-realtime", "-audio", "-transcribe"]
                    .iter()
                    .any(|suffix| id.contains(suffix))
                || result
                    .iter()
                    .any(|m: &polaris_core::ModelOption| m.id == id)
            {
                continue;
            }
            let tokens = |key: &str| item.get(key)?.as_u64()?.try_into().ok().filter(|n: &u32| *n > 0);
            let limits = polaris_core::ModelLimits {
                context: tokens("context_length").or_else(|| tokens("context_window")),
                input: tokens("inputTokenLimit").or_else(|| tokens("max_input_tokens")),
                output: tokens("outputTokenLimit").or_else(|| tokens("max_output_tokens")),
            };
            result.push(polaris_core::ModelOption {
                limits: (limits != polaris_core::ModelLimits::default()).then_some(limits),
                id: id.into(),
                name: item["display_name"]
                    .as_str()
                    .or_else(|| item["displayName"].as_str())
                    .unwrap_or(id)
                    .into(),
                capabilities: None,
                cost_hint: None,
                reasoning_efforts: (profile.protocol == "openai")
                    .then(|| responses_reasoning_efforts(id))
                    .flatten(),
            });
        }
        Ok(result)
    }
}

fn responses_reasoning_efforts(model: &str) -> Option<Vec<polaris_core::ReasoningEffort>> {
    use polaris_core::ReasoningEffort::{High, Low, Max, Medium, Ultra, Xhigh};

    let mut levels = vec![Low, Medium, High, Xhigh, Max];
    match model {
        "gpt-6.2-sol" | "gpt-6.2-astra" | "gpt-6.1-sol" | "gpt-6.1-terra"
        | "gpt-6-sol" | "gpt-6-astra" | "gpt-6" | "gpt-5.6-sol" | "gpt-5.6-terra"
        | "gpt-5.6" => {
            levels.push(Ultra);
        }
        "gpt-6-luna" | "gpt-5.6-luna" | "gpt-reserve" => {}
        _ => return None,
    }
    Some(levels)
}

#[cfg(test)]
mod tests {
    use super::{adapter_for, GenaiClient, LlmClient, ProviderProfile};
    use genai::adapter::AdapterKind;

    #[test]
    fn context_rejection_is_distinct_from_rate_and_auth_errors_and_does_not_expose_body() {
        for body in [
            r#"{"error":{"code":"context_length_exceeded","message":"private prompt"}}"#,
            "prompt is too long: 201000 tokens",
        ] {
            let error = super::provider_error(genai::Error::HttpError {
                status: reqwest::StatusCode::BAD_REQUEST,
                canonical_reason: "Bad Request".into(),
                body: body.into(),
            });
            assert!(matches!(
                error,
                polaris_plugin_sdk::llm::LlmError::ContextLength
            ));
            assert!(!error.to_string().contains("private prompt"));
        }
        for status in [
            reqwest::StatusCode::UNAUTHORIZED,
            reqwest::StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert!(matches!(
                super::provider_error(genai::Error::HttpError {
                    status,
                    canonical_reason: "failure".into(),
                    body: r#"{"error":{"code":"insufficient_quota","message":"credential value"}}"#.into()
                }),
                polaris_plugin_sdk::llm::LlmError::Provider(_)
            ));
        }
    }

    #[test]
    fn genai_classifies_rate_pressure_with_retry_hint_when_available() {
        use genai::{webc, Error, ModelIden};
        use polaris_plugin_sdk::llm::{LlmError, TransientKind};
        use reqwest::{header, StatusCode};
        use std::time::Duration;

        let model = ModelIden::new(AdapterKind::OpenAI, "gpt-test");
        let mut headers = header::HeaderMap::new();
        headers.insert(header::RETRY_AFTER, header::HeaderValue::from_static("7"));
        let error = super::provider_error(Error::WebModelCall {
            model_iden: model.clone(),
            webc_error: webc::Error::ResponseFailedStatus {
                status: StatusCode::TOO_MANY_REQUESTS,
                body: r#"{"error":{"code":"rate_limit_exceeded"}}"#.into(),
                headers: Box::new(headers),
            },
        });
        assert!(matches!(error, LlmError::Transient {
            kind: TransientKind::Http(429), retry_after: Some(d),
        } if d == Duration::from_secs(7)));

        let error = super::provider_error(Error::WebStream {
            model_iden: model.clone(),
            cause: "unavailable".into(),
            error: Box::new(Error::HttpError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                canonical_reason: "Service Unavailable".into(),
                body: String::new(),
            }),
        });
        assert!(matches!(error, LlmError::Transient { kind: TransientKind::Http(503), .. }));
        let error = super::provider_error(Error::StreamParse {
            model_iden: model,
            serde_error: serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
        });
        assert!(!matches!(error, LlmError::Transient { .. }));
    }

    #[test]
    fn openai_protocol_uses_responses_api() {
        assert_eq!(adapter_for("openai").unwrap(), AdapterKind::OpenAIResp);
    }

    #[test]
    fn gpt_name_does_not_enable_compaction_on_chat_completions() {
        let profile = |protocol: &str| ProviderProfile {
            id: "fixture".into(), name: "Fixture".into(), protocol: protocol.into(),
            endpoint: "http://127.0.0.1:9/v1".into(), default_model: "gpt-6.2-sol".into(),
        };
        let model = polaris_plugin_sdk::llm::ModelId::new("gpt-6.2-sol");
        for protocol in ["openai_cc", "anthropic", "gemini", "ollama"] {
            let client = GenaiClient::from_profile_with_key(&profile(protocol), "fixture".into()).unwrap();
            assert!(!client.uses_remote_compaction(&model));
        }
        let client = GenaiClient::from_profile_with_key(&profile("openai"), "fixture".into()).unwrap();
        assert!(client.uses_remote_compaction(&model));
    }

    #[test]
    fn openai_cc_protocol_uses_chat_completions() {
        assert_eq!(adapter_for("openai_cc").unwrap(), AdapterKind::OpenAI);
    }
}
