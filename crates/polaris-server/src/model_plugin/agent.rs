//! A subscription worker owns the agent loop. Polaris handles its scoped tools.
//! Even if the start acknowledgement is lost, the host can revoke the session.
use super::*;
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentCapabilities, AgentClient, AgentEvent, AgentInput, AgentSession,
    SharedSession,
};

mod privacy;
pub use privacy::Privacy;

pub(super) struct Binding {
    pub worker: Arc<Worker>,
    pub profile: ProviderProfile,
    pub privacy: Privacy,
    pub capabilities: AgentCapabilities,
}

#[async_trait]
impl LlmClient for Binding {
    fn agent(&self) -> Option<&dyn AgentClient> {
        Some(self)
    }

    fn supports_single_dispatch(&self) -> bool {
        false
    }

    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        Err(LlmError::Provider("此连接只接受完整的角色任务".into()))
    }
}

impl Binding {
    async fn open(&self, method: &'static str, mut assignment: AgentAssignment) -> Result<Box<Session>> {
        let secrets = self.privacy.load().await?;
        secrets.clean(&mut assignment.instructions);
        secrets.clean(&mut assignment.goal);
        let session = Box::new(Session {
            id: Uuid::new_v4(),
            worker: self.worker.clone(),
            privacy: self.privacy.clone(),
        });
        self.worker
            .call::<()>(method, (session.id, &self.profile, assignment))
            .await?;
        Ok(session)
    }
}

#[async_trait]
impl AgentClient for Binding {
    fn capabilities(&self) -> AgentCapabilities {
        self.capabilities.clone()
    }

    async fn start(&self, assignment: AgentAssignment) -> Result<Box<dyn AgentSession>> {
        Ok(self.open("agent_start", assignment).await?)
    }

    async fn start_shared(&self, assignment: AgentAssignment) -> Result<Option<SharedSession>> {
        if !self.capabilities.native_fork {
            return Ok(None);
        }
        let session = self.open("agent_start_shared", assignment).await?;
        Ok(Some(SharedSession { id: session.id.to_string(), session }))
    }

    async fn forget(&self, session_key: &str) -> Result<()> {
        self.worker
            .call_with_timeout::<()>("agent_forget", session_key, self.worker.policy().agent_close)
            .await
    }
}

struct Session {
    id: Uuid,
    worker: Arc<Worker>,
    privacy: Privacy,
}

#[async_trait]
impl AgentSession for Session {
    async fn input(&self, mut input: AgentInput) -> Result<()> {
        let text = match &mut input {
            AgentInput::ToolResult { content, .. } => content,
            AgentInput::Message { text, .. } => text,
        };
        self.privacy.load().await?.clean(text);
        self.worker.call("agent_input", (self.id, input)).await
    }

    async fn poll(&self) -> Result<Vec<AgentEvent>> {
        self.worker
            .call_with_timeout("agent_poll", self.id, self.worker.policy().agent_poll)
            .await
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let id = self.id;
        let worker = self.worker.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(error) = worker
                    .call_with_timeout::<()>("agent_close", id, worker.policy().agent_close)
                    .await
                {
                    tracing::warn!(%error, "agent shutdown unavailable");
                }
            });
        }
    }
}
