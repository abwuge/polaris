//! Shared provider selection for business roles and memory reflection.
use super::ModelId;
mod selection;
use crate::{orchestrator::RoleClient, Store};
use anyhow::{Context, Result};
use polaris_core::{AppSettings, ModelOption, ProviderProfile, ReasoningEffort, RoleSettings};
pub use selection::{ModelPlan, ModelSelection};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::{sync::OnceCell, time::Instant};

pub use polaris_plugin_sdk::llm::models::{AccountLogin, ConnectedAccount, ModelProvider};

/// Resolve a preference once, when binding a role. Provider levels are opaque
/// and ordered. An absent list gives us no reason to discard an inherited ID.
fn resolve_effort(
    option: Option<&ModelOption>,
    choice: Option<&ReasoningEffort>,
    inherited: Option<&ReasoningEffort>,
) -> ReasoningEffort {
    let levels: Vec<_> = option.and_then(|m| m.reasoning_efforts.as_deref())
        .unwrap_or_default().iter().filter_map(|v| ReasoningEffort::new(v).ok()).collect();
    let advertised = option.and_then(|m| m.default_reasoning_effort.as_ref())
        .and_then(|value| ReasoningEffort::new(value).ok());
    [choice.cloned(), inherited.cloned(), advertised, Some(ReasoningEffort::default())]
        .into_iter().flatten()
        .find(|value| levels.is_empty() || levels.contains(value))
        .unwrap_or_else(|| levels[levels.len() / 2].clone())
}

struct Catalog {
    fetched: Instant,
    options: Result<Arc<Vec<ModelOption>>, String>,
}

struct Inventory {
    signature: String,
    catalog: Arc<OnceCell<Catalog>>,
}

pub struct Models {
    providers: RwLock<Vec<Arc<dyn ModelProvider>>>,
    store: Arc<Store>,
    inventory: Mutex<HashMap<String, Inventory>>,
}
impl Models {
    pub fn new(store: Arc<Store>, providers: Vec<Arc<dyn ModelProvider>>) -> Self {
        Self { providers: RwLock::new(providers), store, inventory: Mutex::default() }
    }

    pub fn tuning(&self) -> polaris_core::RuntimeTuning {
        self.store.tuning()
    }

    pub fn set_providers(&self, providers: Vec<Arc<dyn ModelProvider>>) {
        *self.providers.write().unwrap() = providers;
        self.invalidate_inventory();
    }

    pub fn invalidate_inventory(&self) {
        self.inventory.lock().unwrap().clear();
    }

    pub fn invalidate_provider(&self, id: &str) {
        self.inventory.lock().unwrap().remove(id);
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

    fn discovery_timeout(&self) -> Duration {
        Duration::from_secs(self.store.tuning().discovery_timeout_secs.into())
    }

    fn catalog_ttl(&self, profile: &ProviderProfile) -> Duration {
        let tuning = self.store.tuning();
        Duration::from_secs(u64::from(if profile.model_catalog_url.is_some() {
            tuning.external_catalog_ttl_secs
        } else {
            tuning.catalog_ttl_secs
        }))
    }

    fn cached_catalog(&self, profile: &ProviderProfile) -> Option<Arc<Vec<ModelOption>>> {
        let signature = serde_json::to_string(profile).ok()?;
        let ttl = self.catalog_ttl(profile);
        let inventory = self.inventory.lock().unwrap();
        let slot = inventory.get(&profile.id).filter(|entry| entry.signature == signature)?;
        let catalog = slot.catalog.get().filter(|entry| entry.fetched.elapsed() < ttl)?;
        catalog.options.as_ref().ok().cloned()
    }

    // Each connection shares one in-flight fetch. Invalidating its slot detaches
    // any outstanding fetch, so an old response cannot repopulate the cache.
    async fn catalog(&self, profile: &ProviderProfile) -> Result<Arc<Vec<ModelOption>>> {
        let signature = serde_json::to_string(profile)?;
        let ttl = self.catalog_ttl(profile);
        let slot = {
            let mut inventory = self.inventory.lock().unwrap();
            let entry = inventory.entry(profile.id.clone()).or_insert_with(|| Inventory {
                signature: signature.clone(),
                catalog: Arc::default(),
            });
            if entry.signature != signature
                || entry.catalog.get().is_some_and(|c| c.options.is_err() || c.fetched.elapsed() >= ttl)
            {
                entry.signature = signature;
                entry.catalog = Arc::default();
            }
            entry.catalog.clone()
        };
        let plugin = self.provider(&profile.protocol)?;
        let catalog = slot.get_or_init(|| async {
            let options = plugin.models(profile).await.map(Arc::new).map_err(|e| e.to_string());
            Catalog { fetched: Instant::now(), options }
        }).await;
        catalog.options.clone().map_err(anyhow::Error::msg)
    }

    async fn discover(&self, max_tokens: Option<u64>) -> Result<Vec<(ProviderProfile, Vec<ModelOption>)>> {
        let profiles = self.store.list_providers().await?;
        let discovered = futures_util::future::join_all(profiles.into_iter().map(|profile| async {
            let plugin = self.provider(&profile.protocol).ok()?;
            if max_tokens.is_some() && plugin.agent_only() {
                return None;
            }
            if !tokio::time::timeout(self.discovery_timeout(), plugin.ready(&profile)).await.ok()?.ok()? {
                return None;
            }
            let models = tokio::time::timeout(self.discovery_timeout(), self.catalog(&profile))
                .await.ok().and_then(Result::ok).map(|v| (*v).clone()).unwrap_or_default();
            Some((profile, models))
        })).await;
        Ok(discovered.into_iter().flatten().collect())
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
        let profile = self.profile(profile).await.ok()?;
        let options = tokio::time::timeout(self.discovery_timeout(), self.catalog(&profile))
            .await.ok()?.ok()?;
        options.iter().find(|option| option.id == model)?.limits
    }

    pub(crate) async fn delegation_models(&self, max_tokens: Option<u64>) -> Result<Vec<(ProviderProfile, Vec<ModelOption>)>> {
        let mut models = self.discover(max_tokens).await?;
        models.retain(|(_, options)| !options.is_empty());
        Ok(models)
    }

    async fn select_model(
        &self, provider: &ProviderProfile, role: &RoleSettings, inherited: Option<&ReasoningEffort>,
    ) -> Result<ModelId> {
        let id = if role.model_override.is_empty() {
            &provider.default_model
        } else {
            &role.model_override
        };
        anyhow::ensure!(!id.is_empty(), "请为 {} 选择模型", provider.name);
        let options = tokio::time::timeout(self.discovery_timeout(), self.catalog(provider))
            .await.ok().and_then(Result::ok);
        let option = options.as_ref().and_then(|items| items.iter().find(|item| item.id == *id));
        let effort = resolve_effort(option, role.reasoning_effort.as_ref(), inherited);
        if role.reasoning_effort.as_ref().is_some_and(|requested| requested != &effort)
            && self.provider(&provider.protocol)?.agent_only()
        {
            anyhow::bail!("{} 已不提供指定的思考强度，请重新选择", id);
        }
        Ok(ModelId { id: id.clone(), effort })
    }

    pub(crate) async fn assigned_model(
        &self, role: &RoleSettings, inherited: &ReasoningEffort,
    ) -> Result<ModelId> {
        let profile = self.profile(&role.profile_id).await?;
        self.select_model(&profile, role, Some(inherited)).await
    }

    async fn build_role(
        &self, provider: &ProviderProfile, role: &RoleSettings, inherited: Option<&ReasoningEffort>,
    ) -> Result<RoleClient> {
        let model = self.select_model(provider, role, inherited).await?;
        let client = self.provider(&provider.protocol)?.client(provider).await?;
        Ok(RoleClient { client, model })
    }

    pub async fn role(&self, role: &RoleSettings, primary: &ProviderProfile) -> Result<RoleClient> {
        if role.profile_id.is_empty() || role.profile_id == primary.id {
            self.build_role(primary, role, None).await
        } else {
            self.build_role(&self.profile(&role.profile_id).await?, role, None).await
        }
    }

    pub async fn binding_with_effort(
        &self, role: &RoleSettings, inherited: &ReasoningEffort,
    ) -> Result<RoleClient> {
        let profile = self.profile(&role.profile_id).await?;
        self.build_role(&profile, role, Some(inherited)).await
    }

    pub async fn reflection(
        &self,
        task: polaris_core::TaskId,
        settings: &polaris_core::MemorySettings,
    ) -> Result<RoleClient> {
        if let Some(plan) = self.store.task_model_plan(task).await? {
            let role = if !plan.reflection.profile_id.is_empty() {
                &plan.reflection
            } else if !settings.reflection.profile_id.is_empty() {
                &settings.reflection
            } else {
                &plan.assistant
            };
            return self.binding_with_effort(role, &plan.reasoning_effort).await;
        }
        self.maintenance_model(settings).await
    }

    pub async fn maintenance_model(&self, settings: &polaris_core::MemorySettings) -> Result<RoleClient> {
        if !settings.reflection.profile_id.is_empty() {
            let profile = self.profile(&settings.reflection.profile_id).await?;
            return self.build_role(&profile, &settings.reflection, None).await;
        }
        let app = self.store.load_app_settings().await?;
        let primary = self.primary(&app).await?;
        self.role(&settings.reflection, &primary).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_precedence_respects_provider_levels_and_the_parent() {
        let mut entry = ModelOption {
            id: "vendor-model".into(),
            name: "Custom".into(),
            capabilities: None,
            cost_hint: None,
            limits: None,
            reasoning_efforts: Some(vec!["light".into(), "normal".into(), "deep".into()]),
            default_reasoning_effort: Some("light".into()),
        };
        let deep = ReasoningEffort::new("deep").unwrap();
        let normal = ReasoningEffort::new("normal").unwrap();
        let unknown = ReasoningEffort::new("unsupported").unwrap();
        assert_eq!(resolve_effort(Some(&entry), Some(&normal), Some(&deep)), normal);
        assert_eq!(resolve_effort(Some(&entry), None, Some(&deep)), deep);
        assert_eq!(resolve_effort(Some(&entry), Some(&unknown), Some(&deep)), deep);
        assert_eq!(resolve_effort(Some(&entry), None, Some(&unknown)).as_str(), "light");
        entry.default_reasoning_effort = None;
        assert_eq!(resolve_effort(Some(&entry), None, None), normal);
        entry.reasoning_efforts = Some(vec![]);
        assert_eq!(resolve_effort(Some(&entry), None, Some(&deep)), deep);
        assert_eq!(resolve_effort(None, Some(&unknown), None), unknown);
        assert_eq!(resolve_effort(None, None, None).as_str(), "medium");
    }
}
