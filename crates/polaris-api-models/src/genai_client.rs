//! [`LlmClient`] backed by the [`genai`] crate, configured per provider.
//!
//! Multiple [`ProviderProfile`]s can co-exist; each role picks one by id,
//! and the matching `GenaiClient` is built lazily. Custom endpoints and
//! API keys flow through `ServiceTargetResolver` so OpenAI Responses,
//! OpenAI-compatible Chat Completions gateways, self-hosted Ollama, vLLM,
//! llama.cpp, OpenRouter, etc. just work.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use polaris_core::RuntimeTuning;

static EXECUTION_IDENTITIES: LazyLock<RandomState> = LazyLock::new(RandomState::new);

use async_trait::async_trait;
use futures_util::StreamExt;
use genai::adapter::AdapterKind;
use genai::chat::{
    ChatMessage, ChatOptions, ChatRequest, ChatStreamEvent, ContentPart, MessageContent,
    ReasoningEffort, StopReason, StreamEnd,
};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::Client;
use genai::{ModelIden, ServiceTarget};

use polaris_plugin_sdk::credentials::{load_api_key, read_credential, write_credential};
use polaris_core::ProviderProfile;

use super::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, Role, TokenUsage, TransientKind};
mod ollama;

pub struct GenaiClient {
    inner: Client,
    bounded: Client,
    protocol: String,
    execution_identity: u64,
    replay_scope: String,
    http: polaris_responses::Transport,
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
        Self::with_transport(profile, key, Default::default())
    }

    fn with_transport(
        profile: &ProviderProfile,
        key: String,
        http: polaris_responses::Transport,
    ) -> Result<Self, LlmError> {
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

        let endpoint = endpoint_owned.as_deref().unwrap_or_default();
        let bounded = Client::builder().with_service_target_resolver(resolver.clone())
            .with_reqwest(http.single_attempt(endpoint).clone()).build();
        let client = Client::builder()
            .with_service_target_resolver(resolver)
            .with_reqwest(http.regular(endpoint).clone())
            .build();

        Ok(Self {
            inner: client, bounded,
            protocol: profile.protocol.clone(),
            execution_identity,
            replay_scope: profile.id.clone(),
            http,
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
    fn provider_protocol(&self) -> Option<&str> { Some(&self.protocol) }
    fn supports_native_tools(&self) -> bool { self.protocol == "openai" }
    fn supports_image_generation(&self) -> bool { self.protocol == "openai" }

    async fn generate_image(&self, request: polaris_plugin_sdk::llm::ImageGenerationRequest)
        -> Result<polaris_plugin_sdk::llm::GeneratedImage, LlmError> {
        if !self.supports_image_generation() {
            return Err(LlmError::Provider("当前协议没有原生图像生成工具".into()));
        }
        let target = self.inner.resolve_service_target(ModelIden::new(
            AdapterKind::OpenAIResp, request.model.id.clone(),
        )).await.map_err(provider_error)?;
        let token = target.auth.single_key_value().ok();
        polaris_responses::image_generation::generate_with_idle(
            self.http.single_attempt(target.endpoint.base_url()),
            target.endpoint.base_url(),
            token.as_deref(),
            request,
            None,
            self.http.idle_timeout(),
        )
        .await
    }

    fn uses_remote_compaction(&self, model: &polaris_plugin_sdk::llm::ModelId) -> bool {
        // A GPT model name does not make a Chat Completions endpoint support
        // Responses compaction. Require the actual transport capability.
        self.protocol == "openai"
            && model.id.rsplit('/').next().unwrap_or(&model.id).to_ascii_lowercase().starts_with("gpt-")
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
                request.model.id.clone(),
            ))
            .await
            .map_err(provider_error)?;
        let token = target.auth.single_key_value().unwrap_or_default();
        polaris_responses::remote_compaction::compact(
            self.http.regular(target.endpoint.base_url()),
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
        let target = self.inner.resolve_service_target(ModelIden::new(AdapterKind::OpenAIResp, request.model.id.clone())).await.ok()?;
        let token = target.auth.single_key_value().ok();
        polaris_responses::responses::input_token_bound(self.http.regular(target.endpoint.base_url()), target.endpoint.base_url(), token.as_deref(), &self.replay_scope, request).await
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if self.protocol == "openai" {
            let target = self
                .inner
                .resolve_service_target(ModelIden::new(
                    AdapterKind::OpenAIResp,
                    request.model.id.clone(),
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
        let bounded = polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.try_with(|_|()).is_ok();
        let client = if bounded { &self.bounded } else { &self.inner };
        if self.protocol == "ollama" {
            let target = client.resolve_service_target(ModelIden::new(AdapterKind::Ollama, request.model.id.clone()))
                .await.map_err(provider_error)?;
            let http = if bounded { self.http.single_attempt(target.endpoint.base_url()) } else { self.http.regular(target.endpoint.base_url()) };
            return ollama::complete(
                http,
                target,
                request,
                self.http.idle_timeout(),
                self.http.repetition,
            )
            .await;
        }

        let messages: Vec<ChatMessage> =
            request.messages.into_iter().map(message_to_genai).collect();

        let mut chat_req = ChatRequest::new(messages);
        if let Some(system) = request.system {
            chat_req = chat_req.with_system(system);
        }

        let effort = request.model.effort.as_str();
        let options = ChatOptions::default().with_capture_usage(true);
        let mut options = match self.protocol.as_str() {
            // genai infers effort from model suffixes and maps "max" to "xhigh".
            // Preserve the provider's opaque identifiers in its final payload.
            "openai_cc" | "xai" | "deepseek" => options.with_extra_body(serde_json::json!({
                "model": request.model.id, "reasoning_effort": effort,
            })),
            "anthropic" | "gemini" => match ReasoningEffort::from_keyword(effort) {
                Some(ReasoningEffort::None) | None => return Err(LlmError::Provider(
                    format!("{} 协议无法表示思考强度 {effort}，请更换支持的档位", self.protocol)
                )),
                Some(level) => options.with_reasoning_effort(level),
            },
            _ => unreachable!("protocol validated by adapter_for"),
        };
        if let Some(temp) = request.temperature {
            options = options.with_temperature(temp as f64);
        }
        if let Some(max) = request.max_tokens {
            options = options.with_max_tokens(max);
        }

        let model = ModelIden::new(adapter_for(&self.protocol)?, request.model.id);
        let response = client.exec_chat_stream(model, chat_req, Some(&options))
            .await
            .map_err(|error| visual_provider_error(error, has_images))?;
        consume_genai_stream(
            &self.protocol,
            response.stream,
            has_images,
            self.http.idle_timeout(),
            self.http.repetition,
            MAX_STREAM_TEXT_BYTES,
        )
        .await
    }
}

/// Cumulative UTF-8 byte cap for non-Responses text inference streams.
pub(super) const MAX_STREAM_TEXT_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct TextStreamGuard {
    text: String,
    max_text_bytes: usize,
    policy: polaris_plugin_sdk::plugin_io::RepetitionPolicy,
    text_watch: polaris_responses::RepetitionWatch,
    reasoning_watch: polaris_responses::RepetitionWatch,
}

impl TextStreamGuard {
    pub(super) fn new(
        policy: polaris_plugin_sdk::plugin_io::RepetitionPolicy,
        max_text_bytes: usize,
    ) -> Self {
        Self {
            text: String::new(),
            max_text_bytes,
            policy,
            text_watch: polaris_responses::RepetitionWatch::default(),
            reasoning_watch: polaris_responses::RepetitionWatch::default(),
        }
    }

    pub(super) fn push_text(&mut self, delta: &str) -> Result<(), LlmError> {
        if self.text.len().saturating_add(delta.len()) > self.max_text_bytes {
            return Err(LlmError::Parse(format!(
                "模型输出文本超出上限（>{} 字节）",
                self.max_text_bytes
            )));
        }
        if self.text_watch.repeated(delta, false, &self.policy) {
            return Err(LlmError::Repetition);
        }
        self.text.push_str(delta);
        Ok(())
    }

    pub(super) fn push_reasoning(&mut self, delta: &str) -> Result<(), LlmError> {
        if self.reasoning_watch.repeated(delta, false, &self.policy) {
            return Err(LlmError::Repetition);
        }
        Ok(())
    }

    pub(super) fn take_text(&mut self) -> String {
        std::mem::take(&mut self.text)
    }

    pub(super) fn into_text(self) -> String {
        self.text
    }
}

async fn consume_genai_stream<S>(
    protocol: &str,
    mut stream: S,
    has_images: bool,
    idle: Duration,
    repetition: polaris_plugin_sdk::plugin_io::RepetitionPolicy,
    max_text_bytes: usize,
) -> Result<LlmResponse, LlmError>
where
    S: futures_util::Stream<Item = genai::Result<ChatStreamEvent>> + Unpin,
{
    let mut guard = TextStreamGuard::new(repetition, max_text_bytes);
    let mut deadline = tokio::time::Instant::now() + idle;
    loop {
        let next = match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(event)) => event.map_err(|error| visual_provider_error(error, has_images))?,
            Ok(None) => break,
            Err(_) => return Err(LlmError::transient(TransientKind::Timeout)),
        };
        match next {
            ChatStreamEvent::Chunk(chunk) => {
                if !chunk.content.is_empty() {
                    guard.push_text(&chunk.content)?;
                    deadline = tokio::time::Instant::now() + idle;
                }
            }
            ChatStreamEvent::ReasoningChunk(chunk) => {
                if !chunk.content.is_empty() {
                    guard.push_reasoning(&chunk.content)?;
                    deadline = tokio::time::Instant::now() + idle;
                }
            }
            ChatStreamEvent::ToolCallChunk(_) => return Err(unexpected_tool()),
            ChatStreamEvent::End(end) => return finish_genai(protocol, guard.into_text(), end),
            _ => {}
        }
    }
    Err(LlmError::transient(TransientKind::InterruptedStream))
}

fn unexpected_tool() -> LlmError {
    LlmError::Provider("本次请求未启用原生工具，模型返回的工具调用未执行。".into())
}

enum TextEnd {
    Complete,
    Truncated,
    Refused,
}

fn finish_genai(protocol: &str, text: String, end: StreamEnd) -> Result<LlmResponse, LlmError> {
    let status = match end.captured_stop_reason {
        Some(StopReason::Completed(_) | StopReason::StopSequence(_)) => {
            // genai discards delta.refusal on Chat Completions. Without a
            // visible chunk we cannot distinguish a refusal from empty text.
            if text.is_empty() && matches!(protocol, "openai_cc" | "xai" | "deepseek") {
                return Err(LlmError::Parse("模型未返回可见文本。".into()));
            }
            TextEnd::Complete
        }
        Some(StopReason::MaxTokens(_)) => TextEnd::Truncated,
        Some(StopReason::ToolCall(_)) => return Err(unexpected_tool()),
        Some(StopReason::ContentFilter(_)) => TextEnd::Refused,
        Some(StopReason::Other(reason)) if reason == "refusal" => TextEnd::Refused,
        _ => return Err(LlmError::Parse("模型未返回有效的结束原因。".into())),
    };
    let captured = end.captured_usage.unwrap_or_default();
    let count = |n: i32| u32::try_from(n).ok();
    finish_text(
        text,
        status,
        captured.prompt_tokens.and_then(count),
        captured.completion_tokens.and_then(count),
        captured
            .prompt_tokens_details
            .and_then(|d| d.cached_tokens)
            .and_then(count),
    )
}

fn finish_text(
    text: String,
    status: TextEnd,
    input: Option<u32>,
    output: Option<u32>,
    cached_input_tokens: Option<u32>,
) -> Result<LlmResponse, LlmError> {
    let usage = TokenUsage {
        input_tokens: input.unwrap_or_default(),
        output_tokens: output.unwrap_or_default(),
        cached_input_tokens,
        ..Default::default()
    };
    // Only a full pair of counts can settle a reserved request.
    let measured = input.zip(output).map(|_| usage);
    match status {
        TextEnd::Refused => return Err(LlmError::Refused { usage: measured }),
        TextEnd::Complete if !text.trim().is_empty() => {}
        _ => return Err(LlmError::Incomplete { usage: measured }),
    }
    Ok(LlmResponse {
        tool_calls: vec![],
        replay: None,
        text,
        usage,
    })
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

#[derive(Clone)]
struct ClientPools {
    timeouts: (u32, u32, u32),
    inference: polaris_responses::Transport,
    catalog: reqwest::Client,
    local_catalog: reqwest::Client,
}

pub(crate) struct ApiProvider {
    credentials: PathBuf,
    tuning: tokio::sync::watch::Receiver<RuntimeTuning>,
    pools: Mutex<Option<ClientPools>>,
}

impl ApiProvider {
    pub(crate) fn new(credentials: PathBuf, tuning: tokio::sync::watch::Receiver<RuntimeTuning>) -> Self {
        Self { credentials, tuning, pools: Mutex::new(None) }
    }

    /// Pool credentials are always empty. Each role supplies its own request
    /// headers. Unrelated settings changes keep the existing connections.
    fn pools(&self, tuning: &RuntimeTuning) -> anyhow::Result<ClientPools> {
        let timeouts = (tuning.model_connect_secs, tuning.model_idle_secs, tuning.catalog_connect_secs);
        let mut current = self.pools.lock().unwrap();
        if let Some(pools) = current.as_ref().filter(|p| p.timeouts == timeouts) {
            let mut pools = pools.clone();
            pools.inference.repetition = (*tuning).into();
            return Ok(pools);
        }
        let secs = |n: u32| Duration::from_secs(n.into());
        let catalog = || reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(secs(tuning.catalog_connect_secs));
        let pools = ClientPools {
            timeouts,
            inference: polaris_responses::Transport::new(
                secs(tuning.model_connect_secs), secs(tuning.model_idle_secs), (*tuning).into(),
            ),
            // Never forward provider-specific authentication headers to another origin.
            catalog: catalog().build()?,
            local_catalog: catalog().no_proxy().build()?,
        };
        *current = Some(pools.clone());
        Ok(pools)
    }

    fn key(&self, profile: &ProviderProfile) -> anyhow::Result<Option<String>> {
        read_credential(&self.credentials, &profile.id).map_err(anyhow::Error::msg)
    }

    fn configured_client(
        &self,
        profile: &ProviderProfile,
        transport: polaris_responses::Transport,
    ) -> anyhow::Result<GenaiClient> {
        Ok(GenaiClient::with_transport(
            profile,
            self.key(profile)?.unwrap_or_default(),
            transport,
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
        let tuning = *self.tuning.borrow();
        let pools = self.pools(&tuning)?;
        Ok(std::sync::Arc::new(self.configured_client(profile, pools.inference)?))
    }

    fn has_api_key(&self, profile: &ProviderProfile) -> anyhow::Result<bool> {
        Ok(self.key(profile)?.is_some())
    }

    fn set_api_key(&self, profile: &ProviderProfile, key: &str) -> anyhow::Result<()> {
        write_credential(&self.credentials, &profile.id, key).map_err(anyhow::Error::msg)
    }

    fn cost_description(&self, profile: &ProviderProfile) -> String {
        if polaris_responses::is_loopback_endpoint(&profile.endpoint) {
            "local inference; no remote token charge".into()
        } else {
            "API; price depends on the configured gateway".into()
        }
    }

    async fn models(
        &self,
        profile: &ProviderProfile,
    ) -> anyhow::Result<Vec<polaris_core::ModelOption>> {
        let tuning = *self.tuning.borrow();
        let pools = self.pools(&tuning)?;
        let client = self.configured_client(profile, pools.inference)?;
        let adapter = adapter_for(&profile.protocol)?;
        let target = client
            .inner
            .resolve_service_target(ModelIden::new(adapter, ""))
            .await
            .map_err(|_| anyhow::anyhow!("无法读取模型服务的连接配置"))?;
        let endpoint = target.endpoint.base_url();
        let http = if polaris_responses::is_loopback_endpoint(endpoint) {
            &pools.local_catalog
        } else {
            &pools.catalog
        };
        crate::catalog::fetch(
            profile, endpoint, target.auth.single_key_value().ok().as_deref(),
            http, &tuning,
        ).await
    }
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
            kind: TransientKind::Http(429), retry_after: Some(d), ..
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
            model_catalog_url: None, endpoint: "http://127.0.0.1:9/v1".into(), default_model: "gpt-6.2-sol".into(),
        };
        let model = polaris_plugin_sdk::llm::ModelId::new("gpt-6.2-sol");
        for protocol in ["openai_cc", "anthropic", "gemini", "ollama"] {
            let client = GenaiClient::from_profile_with_key(&profile(protocol), "fixture".into()).unwrap();
            assert_eq!(client.provider_protocol(), Some(protocol));
            assert!(!client.uses_remote_compaction(&model));
        }
        let client = GenaiClient::from_profile_with_key(&profile("openai"), "fixture".into()).unwrap();
        assert!(client.uses_remote_compaction(&model));
    }

    #[test]
    fn openai_cc_protocol_uses_chat_completions() {
        assert_eq!(adapter_for("openai_cc").unwrap(), AdapterKind::OpenAI);
    }

    #[tokio::test]
    async fn generate_image_uses_single_attempt_and_refuses_redirects() {
        use super::LlmError;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://{addr}/v1");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let mut len = 0usize;
            loop {
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; len]).await.unwrap();
            let mut sock = reader.into_inner();
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{addr}/v1/responses\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let profile = ProviderProfile {
            id: "img-test".into(),
            name: "Img".into(),
            protocol: "openai".into(),
            endpoint,
            model_catalog_url: None,
            default_model: "gpt-test".into(),
        };
        let client = GenaiClient::from_profile_with_key(&profile, "k".into()).unwrap();
        let err = client
            .generate_image(polaris_plugin_sdk::llm::ImageGenerationRequest {
                model: "gpt-test".into(),
                prompt: "a red apple".into(),
                size: "1024x1024".into(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::Provider(_)), "{err:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn genai_stream_enforces_text_limit_repetition_and_idle_timeout() {
        use super::{consume_genai_stream, ChatStreamEvent, Duration, LlmError, TransientKind};
        use genai::chat::StreamChunk;
        let policy = polaris_plugin_sdk::plugin_io::RepetitionPolicy::default();

        // 1. Cumulative text byte limit.
        let chunks = vec![
            Ok(ChatStreamEvent::Chunk(StreamChunk {
                content: "0123456789abcdefghij".into(),
            })),
            Ok(ChatStreamEvent::Chunk(StreamChunk {
                content: "klmnopqrstuvwxyz".into(),
            })),
        ];
        let err = consume_genai_stream(
            "openai_cc",
            futures_util::stream::iter(chunks),
            false,
            Duration::from_secs(5),
            policy,
            24,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, LlmError::Parse(_)), "{err:?}");

        // 2. Repetition guard.
        let repeated = "repeat-segment! ".repeat(80);
        let rep_chunks = vec![Ok(ChatStreamEvent::Chunk(StreamChunk {
            content: repeated,
        }))];
        let err = consume_genai_stream(
            "openai_cc",
            futures_util::stream::iter(rep_chunks),
            false,
            Duration::from_secs(5),
            policy,
            64 * 1024,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, LlmError::Repetition), "{err:?}");

        // 3. Empty chunks do not reset idle deadline -> Timeout.
        let empty_keepalive = futures_util::stream::unfold((), |_| async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Some((
                Ok(ChatStreamEvent::Chunk(StreamChunk {
                    content: String::new(),
                })),
                (),
            ))
        });
        let err = consume_genai_stream(
            "openai_cc",
            Box::pin(empty_keepalive),
            false,
            Duration::from_millis(120),
            policy,
            4096,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                LlmError::Transient {
                    kind: TransientKind::Timeout,
                    ..
                }
            ),
            "{err:?}"
        );
    }
}
