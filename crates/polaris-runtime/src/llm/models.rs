//! Shared provider selection for business roles and memory reflection.
use super::{CompactResponse, LlmClient, LlmError, LlmRequest, LlmResponse, ModelId};

mod selection;
use crate::{orchestrator::RoleClient, Store};
use anyhow::{Context, Result};
use polaris_core::{AppSettings, ModelOption, ProviderProfile, ReasoningEffort, RoleSettings};
pub use selection::{ModelPlan, ModelSelection};
use std::sync::{Arc, RwLock, atomic::{AtomicU64, Ordering}};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub use polaris_plugin_sdk::llm::models::{AccountLogin, ConnectedAccount, ModelProvider};

struct ReasoningClient {
    inner: Arc<dyn LlmClient>,
    effort: ReasoningEffort,
}

#[async_trait::async_trait]
impl LlmClient for ReasoningClient {
    fn supports_image_generation(&self) -> bool { self.inner.supports_image_generation() }
    async fn generate_image(&self, request: super::ImageGenerationRequest) -> Result<super::GeneratedImage, LlmError> {
        self.inner.generate_image(request).await
    }
    fn uses_remote_compaction(&self, model: &polaris_plugin_sdk::llm::ModelId) -> bool { self.inner.uses_remote_compaction(model) }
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

    fn supports_single_dispatch(&self) -> bool { self.inner.supports_single_dispatch() }
    fn output_token_ceiling(&self, model: &super::ModelId) -> Option<u32> { self.inner.output_token_ceiling(model) }
    async fn input_token_bound(&self, request: &LlmRequest) -> Option<u64> {
        let mut request = request.clone();
        request.reasoning_effort = Some(self.effort);
        self.inner.input_token_bound(&request).await
    }
    async fn complete(&self, mut request: LlmRequest) -> Result<LlmResponse, LlmError> {
        request.reasoning_effort = Some(self.effort);
        self.inner.complete(request).await
    }

    async fn compact(&self, request: LlmRequest) -> Result<CompactResponse, LlmError> {
        self.inner.compact(request).await
    }
}

struct Inventory {
    generation: u64,
    profiles: String,
    fetched: Instant,
    models: Vec<(ProviderProfile, Vec<ModelOption>)>,
}

pub struct Models {
    providers: RwLock<Vec<Arc<dyn ModelProvider>>>,
    store: Arc<Store>,
    inventory_generation: AtomicU64,
    inventory: Mutex<Option<Inventory>>,
}
impl Models {
    pub fn new(store: Arc<Store>, providers: Vec<Arc<dyn ModelProvider>>) -> Self {
        Self { providers: RwLock::new(providers), store, inventory_generation: AtomicU64::new(0), inventory: Mutex::new(None) }
    }

    pub fn set_providers(&self, providers: Vec<Arc<dyn ModelProvider>>) {
        *self.providers.write().unwrap() = providers;
        self.invalidate_inventory();
    }

    pub fn invalidate_inventory(&self) {
        self.inventory_generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn protocols(&self) -> Vec<String> {
        self.providers.read().unwrap()
            .iter()
            .filter(|p| p.available())
            .flat_map(|p| p.protocols().into_iter().map(str::to_owned))
            .collect()
    }

    pub fn provider(&self, protocol: &str) -> Result<Arc<dyn ModelProvider>> {
        self.providers.read().unwrap()
            .iter()
            .find(|p| p.available() && p.protocols().contains(&protocol))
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
        // One discovery per configuration and short TTL, shared by tasks
        // and by explicit delegation/model selection. Only discovery waits on
        // this mutex; ordinary provider connections remain independent.
        let mut inventory = self.inventory.lock().await;
        let generation = self.inventory_generation.load(Ordering::Acquire);
        let profiles = self.store.list_providers().await?;
        let signature = serde_json::to_string(&profiles)?;
        if let Some(cached) = inventory.as_ref() {
            if cached.generation == generation && cached.profiles == signature
                && cached.fetched.elapsed() < Duration::from_secs(30) {
                return Ok(cached.models.clone());
            }
        }
        let discovered = futures_util::future::join_all(profiles.into_iter().map(|profile| async {
            let plugin = self.provider(&profile.protocol).ok()?;
            if !tokio::time::timeout(std::time::Duration::from_secs(5), plugin.ready(&profile)).await.ok().and_then(Result::ok).unwrap_or(false) {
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
        let models: Vec<_> = discovered.into_iter().flatten().collect();
        if self.inventory_generation.load(Ordering::Acquire) == generation {
            *inventory = Some(Inventory { generation, profiles: signature, fetched: Instant::now(), models: models.clone() });
        }
        Ok(models)
    }

    /// Capacity belongs to a model on a particular connection. Reuse an
    /// already-discovered inventory; never infer limits from its display name.
    pub(crate) async fn limits_for(
        &self, task: polaris_core::TaskId, role: polaris_core::AgentRole, model: &str,
    ) -> Option<polaris_core::ModelLimits> {
        if self.providers.read().unwrap().is_empty() { return None; }
        let profile = if let Some(plan) = self.store.task_model_plan(task).await.ok().flatten() {
            plan.role(role).profile_id.clone()
        } else {
            let app = self.store.load_app_settings().await.ok()?;
            let binding = match role {
                polaris_core::AgentRole::Executor => Some(&app.executor),
                polaris_core::AgentRole::TechDirector => Some(&app.tech_director),
                polaris_core::AgentRole::QualityGate => Some(&app.quality_gate),
                polaris_core::AgentRole::Assistant => None,
            };
            match binding.filter(|binding| !binding.profile_id.is_empty()) {
                Some(binding) => binding.profile_id.clone(),
                None => self.primary(&app).await.ok()?.id,
            }
        };
        self.limits_for_profile(&profile, model).await
    }

    pub(crate) async fn limits_for_profile(&self, profile: &str, model: &str) -> Option<polaris_core::ModelLimits> {
        let find = |inventory: &[(ProviderProfile, Vec<ModelOption>)]| {
            inventory.iter().find(|(p, _)| p.id == profile)?.1.iter()
                .find(|option| option.id == model)?.limits
        };
        {
            let inventory = self.inventory.lock().await;
            if let Some(inventory) = inventory.as_ref().filter(|i| i.generation == self.inventory_generation.load(Ordering::Acquire)) {
                return find(&inventory.models);
            }
        }
        find(&self.discover().await.ok()?)
    }

    pub(crate) async fn delegation_models(&self) -> Result<Vec<(ProviderProfile, Vec<ModelOption>)>> {
        let mut models = self.discover().await?;
        models.retain(|(_, options)| !options.is_empty());
        Ok(models)
    }

    async fn build_role(&self, provider: &ProviderProfile, model_override: &str) -> Result<RoleClient> {
        let model = if model_override.is_empty() {
            &provider.default_model
        } else {
            model_override
        };
        anyhow::ensure!(!model.is_empty(), "请为 {} 选择模型", provider.name);
        let client = self.provider(&provider.protocol)?.client(provider).await?;
        Ok(RoleClient {
            client,
            model: ModelId::new(model),
        })
    }

    pub async fn role(&self, role: &RoleSettings, primary: &ProviderProfile) -> Result<RoleClient> {
        if role.profile_id.is_empty() {
            self.build_role(primary, &role.model_override).await
        } else {
            let provider = self
                .store
                .get_provider(&role.profile_id)
                .await?
                .context("已选择的模型配置不存在")?;
            self.build_role(&provider, &role.model_override).await
        }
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
        self.build_role(&profile, &binding.model_override).await
    }
}
