use super::{chatgpt::ChatGptAuth, LlmClient, LlmError, LlmRequest, LlmResponse};
use async_trait::async_trait;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, LazyLock};

const API_ENDPOINT: &str = "https://api.openai.com/v1";

static EXECUTION_IDENTITIES: LazyLock<RandomState> = LazyLock::new(RandomState::new);

pub struct ChatGptClient {
    auth: Arc<ChatGptAuth>,
    provider_id: String,
    execution_identity: u64,
    http: polaris_responses::Transport,
    responses_session: Option<tokio::sync::Mutex<polaris_responses::responses_ws::Session>>,
}
impl ChatGptClient {
    pub fn new(
        auth: Arc<ChatGptAuth>,
        provider_id: String,
        account_email: &str,
        http: polaris_responses::Transport,
    ) -> Self {
        let execution_identity =
            EXECUTION_IDENTITIES.hash_one((Arc::as_ptr(&auth), &provider_id, account_email));
        Self {
            auth,
            provider_id,
            execution_identity,
            http,
            responses_session: None,
        }
    }

    fn image_http(&self) -> &reqwest::Client {
        self.http.single_attempt(API_ENDPOINT)
    }
}
#[async_trait]
impl LlmClient for ChatGptClient {
    fn supports_native_tools(&self) -> bool { true }
    fn supports_image_generation(&self) -> bool { true }
    async fn generate_image(&self, request: polaris_plugin_sdk::llm::ImageGenerationRequest)
        -> Result<polaris_plugin_sdk::llm::GeneratedImage, LlmError> {
        let token = self.auth.access_token(&self.provider_id).await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        polaris_responses::image_generation::generate(
            self.image_http(),
            API_ENDPOINT,
            Some(&token),
            request,
            Some(subscription_error),
        )
        .await
    }
    fn uses_remote_compaction(&self, _model: &polaris_plugin_sdk::llm::ModelId) -> bool { true }
    fn execution_identity(&self) -> Option<u64> {
        Some(self.execution_identity)
    }

    fn execution_session(&self) -> Option<Arc<dyn LlmClient>> {
        Some(Arc::new(Self {
            auth: self.auth.clone(),
            provider_id: self.provider_id.clone(),
            execution_identity: self.execution_identity,
            http: self.http.clone(),
            responses_session: Some(Default::default()),
        }))
    }

    async fn compact(&self, request: LlmRequest) -> Result<super::CompactResponse, LlmError> {
        let token = self
            .auth
            .access_token(&self.provider_id)
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        polaris_responses::remote_compaction::compact(
            self.http.regular(API_ENDPOINT),
            API_ENDPOINT,
            &token,
            &self.provider_id,
            request,
            Some(subscription_error),
        )
        .await
    }
    async fn input_token_bound(&self, request: &LlmRequest) -> Option<u64> {
        let token = self.auth.access_token(&self.provider_id).await.ok()?;
        polaris_responses::responses::input_token_bound(self.http.regular(API_ENDPOINT), API_ENDPOINT, Some(&token), &self.provider_id, request).await
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let token = self
            .auth
            .access_token(&self.provider_id)
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        let endpoint = API_ENDPOINT;
        if let Some(session) = &self.responses_session {
            return session
                .lock()
                .await
                .complete(&self.http, endpoint, Some(&token), &self.provider_id, request, Some(subscription_error))
                .await;
        }
        polaris_responses::responses::complete(&self.http, endpoint, Some(&token), &self.provider_id, request, Some(subscription_error)).await
    }
}


fn subscription_error(error: &serde_json::Value) -> Option<LlmError> {
    Some(LlmError::Provider(match error["code"].as_str()? {
        "subscription_sharing_usage_limit_exceeded" => "ChatGPT 应用额度已用完，请在 ChatGPT 设置中查看用量".into(),
        "subscription_sharing_user_not_eligible" => "当前账号或工作区无法使用 ChatGPT 订阅".into(),
        "subscription_sharing_usage_unavailable" => "暂时无法查询 ChatGPT 额度，请稍后重试".into(),
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn image_generation_uses_single_attempt_http_client() {
        let dir = tempfile::tempdir().unwrap();
        let auth = ChatGptAuth::new(dir.path().join("credentials")).unwrap();
        let transport = polaris_responses::Transport::new(
            Duration::from_secs(5),
            Duration::from_secs(30),
            Default::default(),
        );
        let client = ChatGptClient::new(auth, "acct-1".into(), "user@example.com", transport.clone());
        assert!(std::ptr::eq(
            client.image_http(),
            client.http.single_attempt(API_ENDPOINT)
        ));
    }
}
