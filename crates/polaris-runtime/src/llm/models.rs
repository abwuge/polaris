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

/// Background reflection is structured JSON extraction and should not inherit
/// an expensive `high` interactive effort unless explicitly configured or pinned.
fn resolve_reflection_effort(
    option: Option<&ModelOption>,
    choice: Option<&ReasoningEffort>,
    inherited: Option<&ReasoningEffort>,
) -> ReasoningEffort {
    let levels: Vec<_> = option
        .and_then(|m| m.reasoning_efforts.as_deref())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| ReasoningEffort::new(v).ok())
        .collect();
    if let Some(explicit) = choice {
        if levels.is_empty() || levels.contains(explicit) {
            return explicit.clone();
        }
    }
    if !levels.is_empty() {
        if let Some(low) = levels
            .iter()
            .find(|level| level.as_str().eq_ignore_ascii_case("low"))
        {
            return low.clone();
        }
        return levels[0].clone();
    }
    let is_heavy = |effort: &ReasoningEffort| {
        matches!(
            effort.as_str().to_ascii_lowercase().as_str(),
            "high" | "xhigh" | "max" | "deep"
        )
    };
    let advertised = option
        .and_then(|m| m.default_reasoning_effort.as_ref())
        .and_then(|value| ReasoningEffort::new(value).ok())
        .filter(|effort| !is_heavy(effort));
    let safe_inherited = inherited.filter(|effort| !is_heavy(effort)).cloned();
    [advertised, safe_inherited, Some(ReasoningEffort::default())]
        .into_iter()
        .flatten()
        .next()
        .unwrap_or_default()
}

/// Routine QA reviews where every required check already passed and no explicit
/// review effort or semantic criteria were requested can safely use a lighter
/// reasoning tier without upgrading an already-light effort or picking a tier
/// outside the provider's advertised catalog.
pub(crate) fn resolve_routine_review_effort(
    option: Option<&ModelOption>,
    current: &ReasoningEffort,
) -> ReasoningEffort {
    let levels: Vec<_> = option
        .and_then(|m| m.reasoning_efforts.as_deref())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| ReasoningEffort::new(v).ok())
        .collect();
    if !levels.is_empty() {
        let current_pos = levels.iter().position(|level| level == current);
        if let Some(low_pos) = levels
            .iter()
            .position(|level| level.as_str().eq_ignore_ascii_case("low"))
        {
            if current_pos.is_none_or(|pos| pos > low_pos) {
                return levels[low_pos].clone();
            }
            return current.clone();
        }
        if let Some(pos) = current_pos {
            return levels[pos.saturating_sub(1)].clone();
        }
        return levels[0].clone();
    }
    match current.as_str().to_ascii_lowercase().as_str() {
        "high" | "xhigh" | "max" => ReasoningEffort::default(),
        _ => current.clone(),
    }
}

struct Catalog {
    fetched: Instant,
    options: Result<Arc<Vec<ModelOption>>, String>,
}

struct Inventory {
    signature: String,
    catalog: Arc<OnceCell<Catalog>>,
    last_good: Option<Arc<Vec<ModelOption>>>,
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

    fn cached_catalog_with_source(
        &self,
        profile: &ProviderProfile,
    ) -> Option<(Arc<Vec<ModelOption>>, &'static str)> {
        let signature = serde_json::to_string(profile).ok()?;
        let ttl = self.catalog_ttl(profile);
        let inventory = self.inventory.lock().unwrap();
        let slot = inventory.get(&profile.id).filter(|entry| entry.signature == signature)?;
        if let Some(options) = slot
            .catalog
            .get()
            .filter(|entry| entry.fetched.elapsed() < ttl)
            .and_then(|entry| entry.options.as_ref().ok())
        {
            return Some((options.clone(), "fresh"));
        }
        slot.last_good
            .as_ref()
            .map(|options| (options.clone(), "last_good"))
    }

    fn cached_catalog(&self, profile: &ProviderProfile) -> Option<Arc<Vec<ModelOption>>> {
        self.cached_catalog_with_source(profile)
            .map(|(options, _)| options)
    }

    // Each connection shares one in-flight fetch. Invalidating its slot detaches
    // any outstanding fetch, so an old response cannot repopulate the cache.
    async fn catalog(&self, profile: &ProviderProfile) -> Result<Arc<Vec<ModelOption>>> {
        let signature = serde_json::to_string(profile)?;
        let ttl = self.catalog_ttl(profile);
        let (slot, stale_fallback) = {
            let mut inventory = self.inventory.lock().unwrap();
            let entry = inventory.entry(profile.id.clone()).or_insert_with(|| Inventory {
                signature: signature.clone(),
                catalog: Arc::default(),
                last_good: None,
            });
            if entry.signature != signature {
                entry.signature = signature.clone();
                entry.catalog = Arc::default();
                entry.last_good = None;
            } else if entry
                .catalog
                .get()
                .is_some_and(|c| c.options.is_err() || c.fetched.elapsed() >= ttl)
            {
                entry.catalog = Arc::default();
            }
            (entry.catalog.clone(), entry.last_good.clone())
        };
        let plugin = self.provider(&profile.protocol)?;
        let catalog = slot.get_or_init(|| async {
            let options = plugin.models(profile).await.map(Arc::new).map_err(|e| e.to_string());
            Catalog { fetched: Instant::now(), options }
        }).await;
        match &catalog.options {
            Ok(options) => {
                let mut inventory = self.inventory.lock().unwrap();
                if let Some(entry) = inventory
                    .get_mut(&profile.id)
                    .filter(|entry| entry.signature == signature && Arc::ptr_eq(&entry.catalog, &slot))
                {
                    entry.last_good = Some(options.clone());
                }
                Ok(options.clone())
            }
            Err(err) => {
                if let Some(fallback) = stale_fallback {
                    tracing::warn!(provider = %profile.id, error = %err, "model catalog refresh failed; reusing last known good inventory");
                    return Ok(fallback);
                }
                Err(anyhow::Error::msg(err.clone()))
            }
        }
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

    pub(crate) async fn routine_review_effort(
        &self,
        role: &RoleSettings,
        current: &ModelId,
    ) -> ReasoningEffort {
        let option = match self.profile(&role.profile_id).await {
            Ok(profile) => tokio::time::timeout(self.discovery_timeout(), self.catalog(&profile))
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|items| items.iter().find(|item| item.id == current.id).cloned()),
            Err(_) => None,
        };
        resolve_routine_review_effort(option.as_ref(), &current.effort)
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

    async fn build_reflection_role(
        &self,
        provider: &ProviderProfile,
        role: &RoleSettings,
        inherited: Option<&ReasoningEffort>,
    ) -> Result<RoleClient> {
        let id = if role.model_override.is_empty() {
            &provider.default_model
        } else {
            &role.model_override
        };
        anyhow::ensure!(!id.is_empty(), "请为 {} 选择模型", provider.name);
        let options = tokio::time::timeout(self.discovery_timeout(), self.catalog(provider))
            .await
            .ok()
            .and_then(Result::ok);
        let option = options
            .as_ref()
            .and_then(|items| items.iter().find(|item| item.id == *id));
        let effort = resolve_reflection_effort(option, role.reasoning_effort.as_ref(), inherited);
        if role
            .reasoning_effort
            .as_ref()
            .is_some_and(|requested| requested != &effort)
            && self.provider(&provider.protocol)?.agent_only()
        {
            anyhow::bail!("{} 已不提供指定的思考强度，请重新选择", id);
        }
        let client = self.provider(&provider.protocol)?.client(provider).await?;
        Ok(RoleClient {
            client,
            model: ModelId::new(id).with_effort(effort),
        })
    }

    pub async fn reflection(
        &self,
        task: polaris_core::TaskId,
        settings: &polaris_core::MemorySettings,
    ) -> Result<RoleClient> {
        if let Some(plan) = self.store.task_model_plan(task).await? {
            if plan.all_roles == Some(true) {
                let role = if !plan.reflection.profile_id.is_empty() {
                    &plan.reflection
                } else {
                    &plan.assistant
                };
                return self.binding_with_effort(role, &plan.reasoning_effort).await;
            }
            if !settings.reflection.profile_id.is_empty()
                || !settings.reflection.model_override.is_empty()
            {
                return self.maintenance_model(settings).await;
            }
            let mut role = if !plan.reflection.profile_id.is_empty() {
                plan.reflection.clone()
            } else {
                plan.assistant.clone()
            };
            if role.reasoning_effort.is_none() {
                role.reasoning_effort = settings.reflection.reasoning_effort.clone();
            }
            let profile = self.profile(&role.profile_id).await?;
            return self
                .build_reflection_role(&profile, &role, Some(&plan.reasoning_effort))
                .await;
        }
        self.maintenance_model(settings).await
    }

    pub async fn maintenance_model(
        &self,
        settings: &polaris_core::MemorySettings,
    ) -> Result<RoleClient> {
        if !settings.reflection.profile_id.is_empty() {
            let profile = self.profile(&settings.reflection.profile_id).await?;
            return self
                .build_reflection_role(&profile, &settings.reflection, None)
                .await;
        }
        let app = self.store.load_app_settings().await?;
        let primary = self.primary(&app).await?;
        self.build_reflection_role(&primary, &settings.reflection, None)
            .await
    }

    /// Resolve an optional independent low-latency/low-cost context-tree
    /// router model. Returns `Ok(None)` when unconfigured so deterministic
    /// tree navigation runs with zero extra model calls.
    pub async fn context_router(
        &self,
        settings: &polaris_core::MemorySettings,
    ) -> Result<Option<RoleClient>> {
        if settings.router.profile_id.is_empty() && settings.router.model_override.is_empty() {
            return Ok(None);
        }
        if !settings.router.profile_id.is_empty() {
            let profile = self.profile(&settings.router.profile_id).await?;
            return Ok(Some(
                self.build_reflection_role(&profile, &settings.router, None)
                    .await?,
            ));
        }
        let app = self.store.load_app_settings().await?;
        let primary = self.primary(&app).await?;
        Ok(Some(
            self.build_reflection_role(&primary, &settings.router, None)
                .await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflection_effort_decouples_from_inherited_high_unless_explicit() {
        let neon = ModelOption {
            id: "gemini-4-neon".into(),
            name: "Neon".into(),
            capabilities: None,
            cost_hint: None,
            limits: None,
            reasoning_efforts: Some(vec!["minimal".into(), "low".into(), "medium".into(), "high".into()]),
            default_reasoning_effort: Some("high".into()),
        };
        let high = ReasoningEffort::new("high").unwrap();
        let medium = ReasoningEffort::new("medium").unwrap();
        assert_eq!(resolve_reflection_effort(Some(&neon), None, Some(&high)).as_str(), "low");
        assert_eq!(resolve_reflection_effort(Some(&neon), Some(&medium), Some(&high)).as_str(), "medium");
        assert_eq!(resolve_reflection_effort(Some(&neon), Some(&high), Some(&high)).as_str(), "high");

        let custom = ModelOption {
            reasoning_efforts: Some(vec!["light".into(), "normal".into(), "deep".into()]),
            default_reasoning_effort: Some("deep".into()),
            ..neon.clone()
        };
        let deep = ReasoningEffort::new("deep").unwrap();
        assert_eq!(resolve_reflection_effort(Some(&custom), None, Some(&deep)).as_str(), "light");
        assert_eq!(resolve_reflection_effort(None, None, Some(&high)).as_str(), "medium");
    }

    #[test]
    fn routine_review_effort_lowers_heavy_tiers_without_upgrading_or_leaving_catalog() {
        let neon = ModelOption {
            id: "gemini-4-neon".into(),
            name: "Neon".into(),
            capabilities: None,
            cost_hint: None,
            limits: None,
            reasoning_efforts: Some(vec!["minimal".into(), "low".into(), "medium".into(), "high".into()]),
            default_reasoning_effort: Some("high".into()),
        };
        let minimal = ReasoningEffort::new("minimal").unwrap();
        let low = ReasoningEffort::new("low").unwrap();
        let medium = ReasoningEffort::new("medium").unwrap();
        let high = ReasoningEffort::new("high").unwrap();
        assert_eq!(resolve_routine_review_effort(Some(&neon), &high).as_str(), "low");
        assert_eq!(resolve_routine_review_effort(Some(&neon), &medium).as_str(), "low");
        assert_eq!(resolve_routine_review_effort(Some(&neon), &low).as_str(), "low");
        assert_eq!(resolve_routine_review_effort(Some(&neon), &minimal).as_str(), "minimal");

        let custom = ModelOption {
            reasoning_efforts: Some(vec!["light".into(), "normal".into(), "deep".into()]),
            default_reasoning_effort: Some("deep".into()),
            ..neon.clone()
        };
        let deep = ReasoningEffort::new("deep").unwrap();
        let normal = ReasoningEffort::new("normal").unwrap();
        let light = ReasoningEffort::new("light").unwrap();
        assert_eq!(resolve_routine_review_effort(Some(&custom), &deep).as_str(), "normal");
        assert_eq!(resolve_routine_review_effort(Some(&custom), &normal).as_str(), "light");
        assert_eq!(resolve_routine_review_effort(Some(&custom), &light).as_str(), "light");

        let single = ModelOption {
            reasoning_efforts: Some(vec!["high".into()]),
            default_reasoning_effort: Some("high".into()),
            ..neon
        };
        assert_eq!(resolve_routine_review_effort(Some(&single), &high).as_str(), "high");

        assert_eq!(resolve_routine_review_effort(None, &high).as_str(), "medium");
        assert_eq!(resolve_routine_review_effort(None, &medium).as_str(), "medium");
        assert_eq!(resolve_routine_review_effort(None, &low).as_str(), "low");
    }

    #[tokio::test]
    async fn reflection_defaults_to_low_effort_and_honors_global_override_on_backlogged_tasks() {
        struct NeonProvider;
        #[async_trait::async_trait]
        impl ModelProvider for NeonProvider {
            fn protocols(&self) -> Vec<&str> {
                vec!["antigravity"]
            }
            async fn client(&self, _: &ProviderProfile) -> Result<Arc<dyn crate::llm::LlmClient>> {
                struct Dummy;
                #[async_trait::async_trait]
                impl crate::llm::LlmClient for Dummy {
                    async fn complete(
                        &self,
                        _: crate::llm::LlmRequest,
                    ) -> std::result::Result<crate::llm::LlmResponse, crate::llm::LlmError> {
                        unreachable!()
                    }
                }
                Ok(Arc::new(Dummy))
            }
            async fn models(&self, _: &ProviderProfile) -> Result<Vec<ModelOption>> {
                Ok(vec![
                    ModelOption {
                        id: "gemini-4-neon".into(),
                        name: "Neon".into(),
                        capabilities: None,
                        cost_hint: None,
                        limits: None,
                        reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
                        default_reasoning_effort: Some("high".into()),
                    },
                    ModelOption {
                        id: "gemini-4-hydrogen".into(),
                        name: "Hydrogen".into(),
                        capabilities: None,
                        cost_hint: None,
                        limits: None,
                        reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
                        default_reasoning_effort: Some("medium".into()),
                    },
                ])
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        let profile = ProviderProfile {
            id: "agy".into(),
            name: "Antigravity".into(),
            protocol: "antigravity".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "gemini-4-neon".into(),
        };
        store.put_provider(&profile).await.unwrap();
        let goal = polaris_core::Goal {
            id: polaris_core::GoalId::new(),
            text: "backlog".into(),
        };
        let task = polaris_core::TaskId::new();
        store.put_goal(&goal).await.unwrap();
        store
            .put_task(
                &polaris_core::TaskState {
                    id: task,
                    goal_id: goal.id,
                    status: polaris_core::TaskStatus::Succeeded,
                },
                "work",
            )
            .await
            .unwrap();
        let mut plan = ModelPlan::default();
        plan.assistant = RoleSettings {
            profile_id: "agy".into(),
            model_override: "gemini-4-neon".into(),
            reasoning_effort: None,
        };
        plan.reflection = plan.assistant.clone();
        plan.reasoning_effort = ReasoningEffort::new("high").unwrap();
        store.save_task_model_plan(task, &plan).await.unwrap();

        let models = Models::new(store.clone(), vec![Arc::new(NeonProvider)]);
        let mut mem = polaris_core::MemorySettings::default();
        let resolved = models.reflection(task, &mem).await.unwrap();
        assert_eq!(resolved.model.id, "gemini-4-neon");
        assert_eq!(resolved.model.effort.as_str(), "low");

        // Explicit global settings override applies immediately to already-backlogged tasks.
        mem.reflection = RoleSettings {
            profile_id: "agy".into(),
            model_override: "gemini-4-hydrogen".into(),
            reasoning_effort: Some(ReasoningEffort::new("medium").unwrap()),
        };
        let overridden = models.reflection(task, &mem).await.unwrap();
        assert_eq!(overridden.model.id, "gemini-4-hydrogen");
        assert_eq!(overridden.model.effort.as_str(), "medium");
    }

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

    #[tokio::test]
    async fn catalog_reuses_last_good_inventory_when_refresh_fails_and_clears_on_invalidation() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FlakyProvider {
            fail: AtomicBool,
        }
        #[async_trait::async_trait]
        impl ModelProvider for FlakyProvider {
            fn protocols(&self) -> Vec<&str> {
                vec!["antigravity"]
            }
            async fn client(&self, _: &ProviderProfile) -> Result<Arc<dyn crate::llm::LlmClient>> {
                unreachable!()
            }
            async fn models(&self, _: &ProviderProfile) -> Result<Vec<ModelOption>> {
                if self.fail.load(Ordering::SeqCst) {
                    anyhow::bail!("检查 Antigravity 登录状态超时");
                }
                Ok(vec![ModelOption {
                    id: "gemini-4-neon".into(),
                    name: "Neon".into(),
                    capabilities: None,
                    cost_hint: None,
                    limits: None,
                    reasoning_efforts: Some(vec!["low".into(), "high".into()]),
                    default_reasoning_effort: Some("high".into()),
                }])
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("catalog.db")).await.unwrap());
        let mut settings = store.load_app_settings().await.unwrap();
        settings.tuning.catalog_ttl_secs = 0;
        store.save_app_settings(&settings).await.unwrap();

        let profile = ProviderProfile {
            id: "agy".into(),
            name: "Antigravity".into(),
            protocol: "antigravity".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "gemini-4-neon".into(),
        };
        let provider = Arc::new(FlakyProvider {
            fail: AtomicBool::new(false),
        });
        let models = Models::new(store, vec![provider.clone()]);

        // First fetch succeeds and populates last_good.
        let initial = models.model_options(&profile).await.unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].id, "gemini-4-neon");

        // Subsequent TTL-expired refresh fails due to bad network -> falls back to last_good.
        provider.fail.store(true, Ordering::SeqCst);
        let fallback = models.model_options(&profile).await.unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].id, "gemini-4-neon");

        // Explicit invalidation clears last_good so refresh errors surface.
        models.invalidate_provider(&profile.id);
        let err = models.model_options(&profile).await.unwrap_err();
        assert!(err.to_string().contains("检查 Antigravity 登录状态超时"));
    }

    #[tokio::test]
    async fn cached_catalog_reuses_last_good_after_ttl_and_respects_signature_and_invalidation() {
        struct StaticProvider;
        #[async_trait::async_trait]
        impl ModelProvider for StaticProvider {
            fn protocols(&self) -> Vec<&str> {
                vec!["antigravity"]
            }
            async fn client(&self, _: &ProviderProfile) -> Result<Arc<dyn crate::llm::LlmClient>> {
                unreachable!()
            }
            async fn models(&self, _: &ProviderProfile) -> Result<Vec<ModelOption>> {
                Ok(vec![
                    ModelOption {
                        id: "gemini-helium".into(),
                        name: "Helium".into(),
                        capabilities: None,
                        cost_hint: None,
                        limits: None,
                        reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()]),
                        default_reasoning_effort: Some("high".into()),
                    },
                    ModelOption {
                        id: "gemini-4-hydrogen".into(),
                        name: "Hydrogen".into(),
                        capabilities: None,
                        cost_hint: None,
                        limits: None,
                        reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
                        default_reasoning_effort: Some("medium".into()),
                    },
                ])
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("cached.db")).await.unwrap());
        let mut settings = store.load_app_settings().await.unwrap();
        settings.tuning.catalog_ttl_secs = 0;
        store.save_app_settings(&settings).await.unwrap();

        let profile = ProviderProfile {
            id: "agy".into(),
            name: "Antigravity".into(),
            protocol: "antigravity".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "gemini-helium".into(),
        };
        store.put_provider(&profile).await.unwrap();
        let models = Models::new(store, vec![Arc::new(StaticProvider)]);

        assert!(models.cached_catalog(&profile).is_none());
        let _ = models.model_options(&profile).await.unwrap();

        // With TTL=0, the fresh entry is immediately expired, yet cached_catalog reuses last_good.
        let (cached, source) = models
            .cached_catalog_with_source(&profile)
            .expect("last_good should remain usable after TTL expiry");
        assert_eq!(source, "last_good");
        assert_eq!(cached.len(), 2);

        // Changing profile signature must not reuse stale inventory.
        let mut changed = profile.clone();
        changed.endpoint = "https://other.example".into();
        assert!(models.cached_catalog(&changed).is_none());

        // Explicit invalidation clears cached_catalog too.
        models.invalidate_provider(&profile.id);
        assert!(models.cached_catalog(&profile).is_none());
    }
}
