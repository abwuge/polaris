use super::{LlmClient};
use anyhow::Result;
use polaris_core::{ModelOption, ProviderAccount, ProviderProfile};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModelBinding {
    pub native_tools: bool,
    pub identity: Option<u64>,
    pub sessions: bool,
    pub remote_compaction: bool,
    pub image_generation: bool,
    #[serde(default)]
    pub single_dispatch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountLoginMode {
    Browser,
    Code,
}

pub struct AccountLogin {
    pub url: String,
    pub needs_code: bool,
    pub detected_email: Option<String>,
    pub attempt_id: Option<String>,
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
    fn available(&self) -> bool { true }
    /// Lets the host filter connections before catalog discovery or login.
    /// An external agent controls how many model calls its assignment needs.
    fn agent_only(&self) -> bool { false }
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
    fn cost_description(&self, _profile: &ProviderProfile) -> String {
        "unknown".into()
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
    async fn begin_with_mode(
        &self,
        id: Option<String>,
        _mode: Option<AccountLoginMode>,
    ) -> Result<AccountLogin> {
        self.begin(id).await
    }
    async fn submit_login_code(&self, _attempt: &str, _code: &str) -> Result<()> {
        anyhow::bail!("此连接方式不支持提交授权码")
    }
    async fn cancel_login(&self, _attempt: &str) -> Result<()> {
        Ok(())
    }
    async fn sign_out(&self, _id: &str) -> Result<bool> {
        anyhow::bail!("此连接方式未使用账号登录")
    }
    async fn forget(&self, _id: &str) -> Result<Option<bool>> {
        Ok(None)
    }
}
