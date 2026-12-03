//! Shared provider selection for business roles and memory reflection.
use super::{CompactResponse, LlmClient, LlmError, LlmRequest, LlmResponse, ModelId};

mod selection;
use crate::{orchestrator::RoleClient, Store};
use anyhow::{Context, Result};
use polaris_core::{AppSettings, ModelOption, ProviderAccount, ProviderProfile, ReasoningEffort, RoleSettings};
pub use selection::{ModelPlan, ModelSelection};
use std::sync::{Arc, RwLock};

pub struct AccountLogin {
    pub url: String,
    pub finish: futures_util::future::BoxFuture<'static, Result<ConnectedAccount>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ConnectedAccount {
    pub profile: ProviderProfile,
    pub models: Option<Vec<ModelOption>>,
}

#[async_trait::async_trait]
pub trait ModelProvider: Send + Sync {
    fn protocols(&self) -> Vec<&str>;
    async fn client(&self, profile: &ProviderProfile) -> Result<Arc<dyn LlmClient>>;
    async fn ready(&self, _profile: &ProviderProfile) -> Result<bool> {
        Ok(true)
    }
    fn has_api_key(&self, _profile: &ProviderProfile) -> Result<bool> {
        Ok(false)
    }
    fn set_api_key(&self, _profile: &ProviderProfile, _key: &str) -> Result<()> {
        anyhow::bail!("此连接方式不使用 API Key")
    }
    fn cost_description(&self, _profile: &ProviderProfile) -> &'static str {
        "unknown"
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

struct ReasoningClient {
    inner: Arc<dyn LlmClient>,
    effort: ReasoningEffort,
}

#[async_trait::async_trait]
impl LlmClient for ReasoningClient {
    fn execution_identity(&self) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.execution_identity()?.hash(&mut hasher);
        self.effort.hash(&mut hasher);
        Some(hasher.finish())
    }

    fn execution_session(&self) -> Option<Arc<dyn LlmClient>> {
        Some(Arc::new(Self { inner: self.inner.execution_session()?, effort: self.effort }))
    }

    async fn complete(&self, mut request: LlmRequest) -> Result<LlmResponse, LlmError> {
        request.reasoning_effort = Some(self.effort);
        self.inner.complete(request).await
    }

    async fn compact(&self, request: LlmRequest) -> Result<CompactResponse, LlmError> {
        self.inner.compact(request).await
    }
}

pub struct Models {
    providers: RwLock<Vec<Arc<dyn ModelProvider>>>,
    store: Arc<Store>,
}
impl Models {
    pub fn new(store: Arc<Store>, providers: Vec<Arc<dyn ModelProvider>>) -> Self {
        Self { providers: RwLock::new(providers), store }
    }

    pub fn set_providers(&self, providers: Vec<Arc<dyn ModelProvider>>) {
        *self.providers.write().unwrap() = providers;
    }

    pub fn protocols(&self) -> Vec<String> {
        self.providers.read().unwrap()
            .iter()
            .flat_map(|p| p.protocols().into_iter().map(str::to_owned))
            .collect()
    }

    pub fn provider(&self, protocol: &str) -> Result<Arc<dyn ModelProvider>> {
        self.providers.read().unwrap()
            .iter()
            .find(|p| p.protocols().contains(&protocol))
            .cloned()
            .context("此连接方式未启用")
    }

    pub async fn profile(&self, id: &str) -> Result<ProviderProfile> {
        self.store
            .get_provider(id)
            .await?
            .context("已选择的模型配置不存在")
    }

    pub async fn primary(&self, settings: &AppSettings) -> Result<ProviderProfile> {
        if !settings.primary_provider.is_empty() {
            return self.profile(&settings.primary_provider).await;
        }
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
        anyhow::bail!("请在设置中连接并选择主模型")
    }
    pub(crate) async fn discover(&self) -> Result<Vec<(ProviderProfile, Vec<ModelOption>)>> {
        let profiles = self.store.list_providers().await?;
        let discovered = futures_util::future::join_all(profiles.into_iter().map(|profile| async {
            let plugin = self.provider(&profile.protocol).ok()?;
            if !plugin.ready(&profile).await.unwrap_or(false) {
                return None;
            }
            let models = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                plugin.models(&profile),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
            Some((profile, models))
        }))
        .await;
        Ok(discovered.into_iter().flatten().collect())
    }

    pub(crate) async fn delegation_models(&self) -> Result<Vec<(ProviderProfile, Vec<ModelOption>)>> {
        let mut models = self.discover().await?;
        models.retain(|(_, options)| !options.is_empty());
        Ok(models)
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
    pub async fn reflection(
        &self,
        task: polaris_core::TaskId,
        settings: &polaris_core::MemorySettings,
    ) -> Result<RoleClient> {
        if let Some(plan) = self.store.task_model_plan(task).await? {
            if !plan.reflection.profile_id.is_empty() {
                return self.binding(&plan.reflection).await;
            }
        }
        self.maintenance_model(settings).await
    }

    pub async fn maintenance_model(&self, settings: &polaris_core::MemorySettings) -> Result<RoleClient> {
        if !settings.reflection.profile_id.is_empty() {
            return self.binding(&settings.reflection).await;
        }
        let app = self.store.load_app_settings().await?;
        let primary = self.primary(&app).await?;
        self.role(&settings.reflection, &primary).await
    }

    pub async fn assistant(&self, plan: &ModelPlan) -> Result<RoleClient> {
        let mut binding = self.binding(&plan.assistant).await?;
        if let Some(effort) = plan.reasoning_effort {
            binding.client = Arc::new(ReasoningClient { inner: binding.client, effort });
        }
        Ok(binding)
    }

    pub async fn binding(&self, binding: &RoleSettings) -> Result<RoleClient> {
        let profile = self.profile(&binding.profile_id).await?;
        self.role(binding, &profile).await
    }
}
