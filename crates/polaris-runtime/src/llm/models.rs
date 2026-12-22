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

/// Background reflection is structured JSON extraction and selects an explicit
/// configured effort when valid, otherwise the lowest advertised tier from the
/// provider's ordered `reasoning_efforts` list (or `None` when none is advertised).
pub(crate) fn resolve_reflection_effort(
    option: Option<&ModelOption>,
    choice: Option<&ReasoningEffort>,
) -> Option<ReasoningEffort> {
    let levels: Vec<_> = option
        .and_then(|m| m.reasoning_efforts.as_deref())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| ReasoningEffort::new(v).ok())
        .collect();
    if let Some(explicit) = choice {
        if levels.is_empty() || levels.contains(explicit) {
            return Some(explicit.clone());
        }
    }
    levels.first().cloned()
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
                polaris_core::AgentRole::Assistant | polaris_core::AgentRole::QualityGate => None,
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

    pub(crate) fn cost_description(&self, profile: &ProviderProfile) -> Option<String> {
        self.provider(&profile.protocol)
            .ok()
            .map(|p| p.cost_description(profile))
            .filter(|s| !s.trim().is_empty())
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
        let resolved = resolve_reflection_effort(option, role.reasoning_effort.as_ref());
        if let (Some(requested), Some(chosen)) = (role.reasoning_effort.as_ref(), resolved.as_ref()) {
            if requested != chosen && self.provider(&provider.protocol)?.agent_only() {
                anyhow::bail!("{} 已不提供指定的思考强度，请重新选择", id);
            }
        }
        let effort = resolved
            .or_else(|| {
                option
                    .and_then(|m| m.default_reasoning_effort.as_ref())
                    .and_then(|value| ReasoningEffort::new(value).ok())
            })
            .or_else(|| inherited.cloned())
            .unwrap_or_default();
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
    fn reflection_effort_uses_ordered_list_lowest_or_explicit_and_none_when_unadvertised() {
        let ordered = ModelOption {
            id: "model-ordered".into(),
            name: "Ordered".into(),
            capabilities: None,
            cost_hint: None,
            limits: None,
            reasoning_efforts: Some(vec!["tier_0".into(), "tier_1".into(), "tier_2".into(), "tier_3".into()]),
            default_reasoning_effort: Some("tier_3".into()),
        };
        let tier_1 = ReasoningEffort::new("tier_1").unwrap();
        let tier_3 = ReasoningEffort::new("tier_3").unwrap();
        let invalid = ReasoningEffort::new("unknown_tier").unwrap();

        // No explicit choice -> lowest tier by list position (levels.first()).
        assert_eq!(
            resolve_reflection_effort(Some(&ordered), None).as_ref().map(ReasoningEffort::as_str),
            Some("tier_0")
        );
        // Valid explicit choice is respected.
        assert_eq!(
            resolve_reflection_effort(Some(&ordered), Some(&tier_1)).as_ref().map(ReasoningEffort::as_str),
            Some("tier_1")
        );
        assert_eq!(
            resolve_reflection_effort(Some(&ordered), Some(&tier_3)).as_ref().map(ReasoningEffort::as_str),
            Some("tier_3")
        );
        // Explicit choice absent from advertised list falls back to lowest tier.
        assert_eq!(
            resolve_reflection_effort(Some(&ordered), Some(&invalid)).as_ref().map(ReasoningEffort::as_str),
            Some("tier_0")
        );

        // When no reasoning_efforts are advertised: explicit passes through, absent returns None.
        let unadvertised = ModelOption {
            reasoning_efforts: None,
            default_reasoning_effort: None,
            ..ordered
        };
        assert_eq!(resolve_reflection_effort(Some(&unadvertised), None), None);
        assert_eq!(resolve_reflection_effort(None, None), None);
        assert_eq!(
            resolve_reflection_effort(None, Some(&tier_3)).as_ref().map(ReasoningEffort::as_str),
            Some("tier_3")
        );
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
}
