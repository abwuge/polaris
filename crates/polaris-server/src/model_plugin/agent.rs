//! A subscription worker owns the agent loop. Polaris handles its scoped tools.
//! Even if the start acknowledgement is lost, the host can revoke the session.
use super::*;
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession,
};
use std::time::Duration;

pub(super) struct Binding {
    pub worker: Arc<Worker>,
    pub profile: ProviderProfile,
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

#[async_trait]
impl AgentClient for Binding {
    async fn start(&self, assignment: AgentAssignment) -> Result<Box<dyn AgentSession>> {
        let session = Box::new(Session {
            id: Uuid::new_v4(),
            worker: self.worker.clone(),
        });
        self.worker
            .call::<()>("agent_start", (session.id, &self.profile, assignment))
            .await?;
        Ok(session)
    }
}

struct Session {
    id: Uuid,
    worker: Arc<Worker>,
}

#[async_trait]
impl AgentSession for Session {
    async fn input(&self, input: AgentInput) -> Result<()> {
        self.worker.call("agent_input", (self.id, input)).await
    }

    async fn poll(&self) -> Result<Vec<AgentEvent>> {
        self.worker
            .call_with_timeout("agent_poll", self.id, Duration::from_secs(45))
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
                    .call_with_timeout::<()>("agent_close", id, Duration::from_secs(10))
                    .await
                {
                    tracing::warn!(%error, "agent shutdown unavailable");
                }
            });
        }
    }
}
