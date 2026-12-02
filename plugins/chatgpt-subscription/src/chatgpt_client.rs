use super::{chatgpt::ChatGptAuth, LlmClient, LlmError, LlmRequest, LlmResponse};
use async_trait::async_trait;
use std::sync::Arc;

pub struct ChatGptClient {
    auth: Arc<ChatGptAuth>,
    provider_id: String,
    http: reqwest::Client,
    responses_session: Option<tokio::sync::Mutex<polaris_api_models::responses_ws::Session>>,
}
impl ChatGptClient {
    pub fn new(auth: Arc<ChatGptAuth>, provider_id: String) -> Self {
        Self {
            auth,
            provider_id,
            http: polaris_api_models::http_client(),
            responses_session: None,
        }
    }
}
#[async_trait]
impl LlmClient for ChatGptClient {
    fn execution_session(&self) -> Option<Arc<dyn LlmClient>> {
        Some(Arc::new(Self {
            auth: self.auth.clone(),
            provider_id: self.provider_id.clone(),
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
        polaris_api_models::remote_compaction::compact(
            &self.http,
            "https://api.openai.com/v1",
            &token,
            request,
        )
        .await
    }
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let token = self
            .auth
            .access_token(&self.provider_id)
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        let endpoint = "https://api.openai.com/v1";
        if let Some(session) = &self.responses_session {
            return session
                .lock()
                .await
                .complete(&self.http, endpoint, Some(&token), request)
                .await;
        }
        polaris_api_models::responses::complete(&self.http, endpoint, Some(&token), request).await
    }
}
