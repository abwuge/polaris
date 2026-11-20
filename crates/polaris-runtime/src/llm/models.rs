//! Shared provider selection for business roles and memory reflection.
use super::{LlmClient, ModelId};
use crate::{orchestrator::RoleClient, Store};
use anyhow::{Context, Result};
use polaris_core::{AppSettings, ModelOption, ProviderAccount, ProviderProfile, RoleSettings};
use std::sync::Arc;

pub struct AccountLogin {
    pub url: String,
    pub finish: futures_util::future::BoxFuture<'static, Result<ProviderProfile>>,
}

#[async_trait::async_trait]
pub trait ModelProvider: Send + Sync {
    fn protocols(&self) -> &[&str];
    async fn client(&self, profile: &ProviderProfile) -> Result<Arc<dyn LlmClient>>;
    async fn ready(&self, _profile: &ProviderProfile) -> Result<bool> {
        Ok(true)
    }
    async fn account(&self, _id: &str) -> Result<Option<ProviderAccount>> {
        Ok(None)
    }
    async fn models(&self, _profile: &ProviderProfile) -> Result<Vec<ModelOption>> {
        Ok(Vec::new())
    }
    async fn begin(&self, _id: Option<String>) -> Result<AccountLogin> {
        anyhow::bail!("此连接方式不支持账号登录")
    }
    async fn sign_out(&self, _id: &str) -> Result<bool> {
        anyhow::bail!("此连接方式未使用账号登录")
    }
    async fn forget(&self, _id: &str) -> Result<Option<bool>> {
        Ok(None)
    }
}

pub struct Models {
    providers: Vec<Arc<dyn ModelProvider>>,
    store: Arc<Store>,
}
impl Models {
    pub fn new(store: Arc<Store>, providers: Vec<Arc<dyn ModelProvider>>) -> Self {
        Self { providers, store }
    }

    pub fn protocols(&self) -> Vec<String> {
        self.providers
            .iter()
            .flat_map(|p| p.protocols().iter().map(|protocol| (*protocol).to_owned()))
            .collect()
    }

    pub fn provider(&self, protocol: &str) -> Result<&dyn ModelProvider> {
        self.providers
            .iter()
            .find(|p| p.protocols().contains(&protocol))
            .map(Arc::as_ref)
            .context("此连接方式未启用")
    }

    pub async fn profile(&self, id: &str) -> Result<ProviderProfile> {
        self.store
            .get_provider(id)
            .await?
            .context("已选择的模型配置不存在")
    }

    pub async fn primary(&self, settings: &AppSettings) -> Result<ProviderProfile> {
        // Empty role bindings mean automatic selection; explicit bindings must exist.
        let id = [
            &settings.executor,
            &settings.assistant,
            &settings.quality_gate,
            &settings.tech_director,
        ]
        .into_iter()
        .find(|role| !role.profile_id.is_empty())
        .map(|role| role.profile_id.as_str());
        match id {
            Some(id) => self
                .store
                .get_provider(id)
                .await?
                .context("已选择的模型配置不存在"),
            None => {
                for provider in self.store.list_providers().await? {
                    if provider.default_model.is_empty() {
                        continue;
                    }
                    let Ok(plugin) = self.provider(&provider.protocol) else {
                        continue;
                    };
                    if !plugin.ready(&provider).await? {
                        continue;
                    }
                    return Ok(provider);
                }
                anyhow::bail!("请在设置中连接模型")
            }
        }
    }
    pub async fn role(&self, role: &RoleSettings, primary: &ProviderProfile) -> Result<RoleClient> {
        let provider = if role.profile_id.is_empty() {
            primary.clone()
        } else {
            self.store
                .get_provider(&role.profile_id)
                .await?
                .context("已选择的模型配置不存在")?
        };
        let model = if role.model_override.is_empty() {
            &provider.default_model
        } else {
            &role.model_override
        };
        anyhow::ensure!(!model.is_empty(), "请为 {} 选择模型", provider.name);
        let client = self.provider(&provider.protocol)?.client(&provider).await?;
        Ok(RoleClient {
            client,
            model: ModelId::new(model.clone()),
        })
    }
    pub async fn reflection(&self, settings: &polaris_core::MemorySettings) -> Result<RoleClient> {
        let app = self.store.load_app_settings().await?;
        let primary = self.primary(&app).await?;
        let mut role = app.quality_gate;
        if !settings.reflection.profile_id.is_empty() {
            role = settings.reflection.clone();
        }
        if !settings.reflection.model_override.is_empty() {
            role.model_override = settings.reflection.model_override.clone();
        }
        self.role(&role, &primary).await
    }
}
