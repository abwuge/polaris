//! Unified role-turn pipeline combining optional chat guidance, memory recall,
//! transient retry, and durable context persistence in a single `LlmClient`.

use std::collections::BTreeMap;
use std::sync::Arc;

use polaris_core::{AgentId, AgentRole, TaskId};
use serde_json::Value;

use super::allowance::TaskAllowance;
use super::durable::{DurableTransport,SendAuthorization};
use super::{LlmClient, LlmError, LlmRequest, LlmResponse, ModelId};
use crate::memory::{MemoryEnricher, MemoryService};
use crate::Store;

pub(crate) mod agent;
#[cfg(test)]
mod decision_authorization_tests;

pub(crate) struct TurnPipeline {
    transport: DurableTransport,
    guidance: bool,
    memory: Option<Arc<MemoryEnricher>>,
    retry: bool,
}

impl TurnPipeline {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn role(
        inner: Arc<dyn LlmClient>,
        store: Arc<Store>,
        task: TaskId,
        role: AgentRole,
        agent: AgentId,
        memory: Option<Arc<MemoryService>>,
        allowance: Option<Arc<TaskAllowance>>,
        output_ceiling: Option<u32>,
    ) -> Arc<dyn LlmClient> {
        let memory = memory.map(|service| Arc::new(MemoryEnricher::new(service, task, role, agent)));
        Arc::new(Self {
            transport: DurableTransport::new(inner, store, task, agent, allowance, output_ceiling),
            guidance: true,
            memory,
            retry: true,
        })
    }

    pub(crate) fn guidance_only(
        inner: Arc<dyn LlmClient>,
        store: Arc<Store>,
        task: TaskId,
        agent: AgentId,
    ) -> Arc<dyn LlmClient> {
        Arc::new(Self {
            transport: DurableTransport::new(inner, store, task, agent, None, None),
            guidance: true,
            memory: None,
            retry: false,
        })
    }

    pub(crate) fn memory_only(
        inner: Arc<dyn LlmClient>,
        service: Arc<MemoryService>,
        task: TaskId,
        role: AgentRole,
        agent: AgentId,
    ) -> Arc<dyn LlmClient> {
        let store = service.store.clone();
        let memory = MemoryEnricher::new(service, task, role, agent);
        Arc::new(Self {
            transport: DurableTransport::new(inner, store, task, agent, None, None),
            guidance: false,
            memory: Some(Arc::new(memory)),
            retry: false,
        })
    }

    async fn dispatch(
        &self,
        request: LlmRequest,
        staged: &BTreeMap<String, Value>,
        revoked: Option<&'static str>,
        task_tokens_left: Option<u64>,
    ) -> Result<(LlmResponse, bool), LlmError> {
        let authorization = self.memory.as_deref().zip(request.prompt_cache_key.as_ref())
            .and_then(|(memory,key)| {
                let cursor=staged.get(&format!("memory:{key}"))?;
                MemoryEnricher::has_decision_disclosure(cursor).then_some(SendAuthorization{memory,cursor})
            });
        if self.retry {
            // Each retransmission crosses the same durable pre-dispatch boundary.
            super::retry::retry(
                self.transport.store.tuning(),
                Some((self.transport.task, self.transport.agent)),
                || {
                    self.transport.execute(
                        request.clone(),
                        staged,
                        revoked,
                        task_tokens_left,
                        authorization,
                    )
                },
            )
            .await
        } else {
            self.transport
                .execute(request, staged, revoked, task_tokens_left, authorization)
                .await
        }
    }

    async fn execute(&self, mut request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let native = !request.tools.is_empty();
        let mut frame = crate::acquisition::FRAME.try_with(Clone::clone).ok();
        let mut base_staged = BTreeMap::new();

        if self.guidance {
            crate::chat::prepare_guidance(
                &self.transport.store,
                self.transport.task,
                self.transport.agent,
                &mut request,
                frame.as_mut().map(|f| &mut f.seen),
                &mut base_staged,
            )
            .await?;
        }

        let (response, reused) = if let Some(memory) = &self.memory {
            let dispatch = |req: LlmRequest,
                            staged: BTreeMap<String, Value>,
                            revoked: Option<&'static str>,
                            remaining: Option<u64>| async move {
                self.dispatch(req, &staged, revoked, remaining).await
            };
            match frame {
                Some(frame) => {
                    crate::acquisition::FRAME
                        .scope(frame, memory.execute(request, &base_staged, dispatch))
                        .await?
                }
                None => memory.execute(request, &base_staged, dispatch).await?,
            }
        } else {
            let remaining = frame.as_ref().and_then(|f| f.task_tokens_left);
            self.dispatch(request, &base_staged, None, remaining).await?
        };

        if !reused && self.guidance && !native {
            crate::chat::capture_project_rules(
                &self.transport.store,
                self.transport.task,
                self.transport.agent,
                &response.text,
            )
            .await;
        }
        Ok(response)
    }
}

#[async_trait::async_trait]
impl LlmClient for TurnPipeline {
    fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> {
        self.transport.inner.agent().map(|_| self as _)
    }
    fn provider_protocol(&self) -> Option<&str> { self.transport.inner.provider_protocol() }
    fn supports_native_tools(&self) -> bool { self.transport.inner.supports_native_tools() }
    fn uses_remote_compaction(&self, model: &ModelId) -> bool {
        self.transport.inner.uses_remote_compaction(model)
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        super::durable::in_turn(self.execute(request)).await
    }
}
