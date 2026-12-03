use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use polaris_core::{ModelOption, ProviderAccount, ProviderProfile};
use polaris_runtime::{
    llm::{
        models::{AccountLogin, ModelProvider},
        CompactResponse, LlmClient, LlmError, LlmRequest, LlmResponse,
    },
    plugin_io::Worker,
};
use uuid::Uuid;

pub struct AccountPlugin {
    pub worker: Arc<Worker>,
    pub protocols: [String; 1],
}

#[async_trait]
impl ModelProvider for AccountPlugin {
    fn protocols(&self) -> Vec<&str> {
        vec![&self.protocols[0]]
    }

    async fn client(&self, profile: &ProviderProfile) -> Result<Arc<dyn LlmClient>> {
        anyhow::ensure!(self.ready(profile).await?, "请先在模型与账号中完成授权");
        Ok(Arc::new(Client {
            worker: self.worker.clone(),
            profile: profile.clone(),
        }))
    }

    async fn ready(&self, profile: &ProviderProfile) -> Result<bool> {
        self.worker.call("ready", profile).await
    }

    async fn account(&self, id: &str) -> Result<Option<ProviderAccount>> {
        self.worker.call("account", id).await
    }

    async fn models(&self, profile: &ProviderProfile) -> Result<Vec<ModelOption>> {
        self.worker.call("models", profile).await
    }

    async fn begin(&self, id: Option<String>) -> Result<AccountLogin> {
        let (attempt, url): (Uuid, String) = self.worker.call("begin_login", id).await?;
        let worker = self.worker.clone();
        Ok(AccountLogin {
            url,
            finish: Box::pin(async move { worker.call("finish_login", attempt).await }),
        })
    }

    async fn sign_out(&self, id: &str) -> Result<bool> {
        self.worker.call("sign_out", id).await
    }

    async fn forget(&self, id: &str) -> Result<Option<bool>> {
        self.worker.call("forget", id).await
    }
}

struct Client {
    worker: Arc<Worker>,
    profile: ProviderProfile,
}

impl Client {
    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        request: LlmRequest,
    ) -> Result<T, LlmError> {
        self.worker
            .call::<Result<T, LlmError>>(method, (&self.profile, request))
            .await
            .map_err(|error| LlmError::Provider(error.to_string()))?
    }
}

#[async_trait]
impl LlmClient for Client {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if request.has_images() {
            self.request("complete_visual", request).await.map_err(|error| match error {
                LlmError::Provider(detail) => LlmError::Provider(format!(
                    "{detail}；请更新模型插件并确认模型支持图片输入，或移除图片后重试"
                )),
                error => error,
            })
        } else {
            self.request("complete", request).await
        }
    }

    async fn compact(&self, request: LlmRequest) -> Result<CompactResponse, LlmError> {
        self.request("compact", request).await
    }
}
