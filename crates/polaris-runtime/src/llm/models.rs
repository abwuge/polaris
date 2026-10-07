//! Shared provider selection for business roles and memory reflection.
use super::{
    chatgpt::ChatGptAuth, chatgpt_client::ChatGptClient, genai_client::GenaiClient, LlmClient,
    ModelId,
};
use crate::{orchestrator::RoleClient, Store};
use anyhow::{Context, Result};
use polaris_core::{AppSettings, Protocol, ProviderProfile, RoleSettings};
use std::sync::Arc;
pub struct Models {
    pub auth: Arc<ChatGptAuth>,
    store: Arc<Store>,
}
impl Models {
    pub fn new(store: Arc<Store>, home: std::path::PathBuf) -> Self {
        Self {
            auth: ChatGptAuth::new(home),
            store,
        }
    }
    pub async fn primary(&self, settings: &AppSettings) -> Result<ProviderProfile> {
        // Empty role bindings mean automatic selection; explicit bindings must exist.
        let id = [
            &settings.executor,
            &settings.goal_keeper,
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
                    if provider.protocol == Protocol::ChatGpt
                        && !self
                            .auth
                            .account(&provider.id)
                            .await?
                            .is_some_and(|a| a.plan_enabled)
                    {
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
        let client: Arc<dyn LlmClient> = if provider.protocol == Protocol::ChatGpt {
            anyhow::ensure!(
                self.auth
                    .account(&provider.id)
                    .await?
                    .is_some_and(|a| a.plan_enabled),
                "请登录 ChatGPT 并授权使用订阅"
            );
            Arc::new(ChatGptClient::new(self.auth.clone(), provider.id.clone()))
        } else {
            Arc::new(GenaiClient::from_profile(&provider)?)
        };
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
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn automatic_selection_does_not_hide_deleted_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
        let models = Models::new(store.clone(), dir.path().into());
        store
            .put_provider(&ProviderProfile {
                id: "signed-out".into(),
                name: "ChatGPT".into(),
                protocol: Protocol::ChatGpt,
                endpoint: "https://api.openai.com/v1".into(),
                default_model: "test".into(),
            })
            .await
            .unwrap();
        let profile = ProviderProfile {
            id: "model".into(),
            name: "Model".into(),
            protocol: Protocol::Ollama,
            endpoint: "http://localhost:11434".into(),
            default_model: "local".into(),
        };
        store.put_provider(&profile).await.unwrap();
        let mut settings = AppSettings::default();
        assert_eq!(models.primary(&settings).await.unwrap().id, "model");
        settings.executor.profile_id = "deleted".into();
        assert!(models.primary(&settings).await.is_err());
        assert!(models.role(&settings.executor, &profile).await.is_err());
    }
}
