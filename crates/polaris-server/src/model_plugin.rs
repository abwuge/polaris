use polaris_plugin_sdk::plugin_io::Worker;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use polaris_core::{ModelOption, ProviderAccount, ProviderProfile};
use polaris_plugin_sdk::{
    agent::AgentCapabilities,
    llm::{
        models::{AccountLogin, AccountLoginMode, ModelProvider},
        CompactResponse, LlmClient, LlmError, LlmRequest, LlmResponse,
    },
};
use serde::Deserialize;
use uuid::Uuid;

mod agent;
pub use agent::Privacy as AgentPrivacy;

#[derive(Deserialize)]
#[serde(untagged)]
enum BeginLoginReply {
    Rich(Uuid, String, bool, Option<String>),
    Legacy(Uuid, String),
}

pub struct AccountPlugin {
    pub worker: Arc<Worker>,
    pub protocols: [String; 1],
    pub cost_description: String,
    pub has_account: bool,
    pub agent: Option<(AgentPrivacy, AgentCapabilities)>,
}

#[async_trait]
impl ModelProvider for AccountPlugin {
    fn cost_description(&self, _profile: &ProviderProfile) -> String { self.cost_description.clone() }
    fn available(&self) -> bool { self.worker.is_alive() }
    fn agent_only(&self) -> bool { self.agent.is_some() }
    fn protocols(&self) -> Vec<&str> {
        vec![&self.protocols[0]]
    }

    async fn client(&self, profile: &ProviderProfile) -> Result<Arc<dyn LlmClient>> {
        if let Some((privacy, capabilities)) = &self.agent {
            return Ok(Arc::new(agent::Binding {
                worker: self.worker.clone(),
                profile: profile.clone(),
                privacy: privacy.clone(),
                capabilities: capabilities.clone(),
            }));
        }
        let binding: polaris_plugin_sdk::llm::models::ModelBinding = self.worker.call("model_binding", profile).await?;
        Ok(Arc::new(Client {
            worker: self.worker.clone(),
            profile: profile.clone(),
            binding,
            session: None,
        }))
    }

    async fn ready(&self, profile: &ProviderProfile) -> Result<bool> {
        self.worker.call("ready", profile).await
    }

    async fn account(&self, id: &str) -> Result<Option<ProviderAccount>> {
        if !self.has_account {
            return Ok(None);
        }
        self.worker.call("account", id).await
    }

    async fn models(&self, profile: &ProviderProfile) -> Result<Vec<ModelOption>> {
        self.worker.call("models", profile).await
    }

    async fn begin(&self, id: Option<String>) -> Result<AccountLogin> {
        if !self.has_account {
            anyhow::bail!("此代理插件不使用账号登录流程");
        }
        self.begin_with_mode(id, None).await
    }

    async fn begin_with_mode(
        &self,
        id: Option<String>,
        mode: Option<AccountLoginMode>,
    ) -> Result<AccountLogin> {
        if !self.has_account {
            anyhow::bail!("此代理插件不使用账号登录流程");
        }
        let reply: BeginLoginReply = match mode {
            Some(mode) => self.worker.call("begin_login_mode", (id, mode)).await?,
            None => self.worker.call("begin_login", id).await?,
        };
        let (attempt, url, needs_code, detected_email) = match reply {
            BeginLoginReply::Rich(attempt, url, needs_code, detected_email) => {
                (attempt, url, needs_code, detected_email)
            }
            BeginLoginReply::Legacy(attempt, url) => (attempt, url, false, None),
        };
        let worker = self.worker.clone();
        Ok(AccountLogin {
            url,
            needs_code,
            detected_email,
            attempt_id: Some(attempt.to_string()),
            finish: Box::pin(async move { worker.call("finish_login", attempt).await }),
        })
    }

    async fn submit_login_code(&self, attempt: &str, code: &str) -> Result<()> {
        if !self.has_account {
            anyhow::bail!("此代理插件不使用账号登录流程");
        }
        let attempt = Uuid::parse_str(attempt)?;
        let _: () = self.worker.call("submit_login_code", (attempt, code)).await?;
        Ok(())
    }

    async fn cancel_login(&self, attempt: &str) -> Result<()> {
        if !self.has_account {
            return Ok(());
        }
        let attempt = Uuid::parse_str(attempt)?;
        let _: () = self.worker.call("cancel_login", attempt).await?;
        Ok(())
    }

    async fn sign_out(&self, id: &str) -> Result<bool> {
        if !self.has_account {
            return Ok(false);
        }
        self.worker.call("sign_out", id).await
    }

    async fn forget(&self, id: &str) -> Result<Option<bool>> {
        if !self.has_account {
            return Ok(None);
        }
        self.worker.call("forget", id).await
    }
}

struct Session {
    id: Uuid,
    opened: tokio::sync::OnceCell<()>,
}

struct Client {
    worker: Arc<Worker>,
    profile: ProviderProfile,
    binding: polaris_plugin_sdk::llm::models::ModelBinding,
    session: Option<Session>,
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(session) = &self.session {
            let id = session.id;
            let worker = self.worker.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = worker.call_with_timeout::<()>("close_session", id, worker.policy().session_close).await;
                });
            }
        }
    }
}

impl Client {
    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        request: LlmRequest,
    ) -> Result<T, LlmError> {
        let session = if let Some(session) = &self.session {
            session.opened.get_or_try_init(|| async {
                self.worker.call::<()>("open_session", (session.id, &self.profile, self.binding.identity)).await
            }).await.map_err(|e| LlmError::Provider(e.to_string()))?;
            Some(session.id)
        } else {
            None
        };
        let data = (&self.profile, session, request);
        if method == "complete" {
            self.worker.complete(data).await
        } else {
            self.worker.call(method, data).await
        }
        .map_err(|error| LlmError::Provider(error.to_string()))?
    }
}

#[async_trait]
impl LlmClient for Client {
    fn supports_native_tools(&self) -> bool { self.binding.native_tools }
    fn supports_single_dispatch(&self) -> bool { self.binding.single_dispatch }
    async fn input_token_bound(&self, request: &LlmRequest) -> Option<u64> {
        if !self.binding.single_dispatch { return None }
        self.request::<Option<u64>>("input_bound", request.clone()).await.ok().flatten()
    }
    fn supports_image_generation(&self) -> bool { self.binding.image_generation }
    async fn generate_image(&self, request: polaris_plugin_sdk::llm::ImageGenerationRequest)
        -> Result<polaris_plugin_sdk::llm::GeneratedImage, LlmError> {
        if !self.binding.image_generation {
            return Err(LlmError::Provider("当前插件未提供原生图像生成".into()));
        }
        self.worker.call::<Result<polaris_plugin_sdk::llm::GeneratedImage,LlmError>>(
            "generate_image", (&self.profile, request)).await
            .map_err(|error| LlmError::Provider(error.to_string()))?
    }
    fn uses_remote_compaction(&self, _model: &polaris_plugin_sdk::llm::ModelId) -> bool { self.binding.remote_compaction }
    fn execution_identity(&self) -> Option<u64> {
        self.binding.identity
    }
    fn execution_session(&self) -> Option<Arc<dyn LlmClient>> {
        self.binding.sessions.then(|| Arc::new(Client {
            worker: self.worker.clone(),
            profile: self.profile.clone(),
            binding: self.binding,
            session: Some(Session { id: Uuid::new_v4(), opened: Default::default() }),
        }) as Arc<dyn LlmClient>)
    }
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.request("complete", request).await
    }
    async fn compact(&self, request: LlmRequest) -> Result<CompactResponse, LlmError> {
        self.request("compact", request).await
    }
}
