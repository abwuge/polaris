//! A delegation may nominate a shared investigation. One of its children
//! performs it; siblings join the same native checkpoint, never a transcript
//! synthesized from the operation log.
use super::*;
use crate::executor::{EvidenceManifest, SharedReads};
use crate::llm::{durable::SharedWindow, FunctionCall, LlmError};
use polaris_plugin_sdk::agent::{AgentClient, AgentEvent, AgentInput, SharedSession};
use serde_json::Value;
use std::collections::HashSet;

mod native;

pub(super) struct Discovery {
    phase: Mutex<Phase>,
    leader: watch::Sender<Option<String>>,
}
struct ReadyDiscovery {
    seed: Option<Seed>,
    model: ModelId,
    binding: Option<RoleSettings>,
    identity: Option<u64>,
    reads: SharedReads,
    manifest: EvidenceManifest,
}

enum Phase {
    Pending(String),
    Independent,
    Ready(Box<ReadyDiscovery>),
}

enum Seed {
    Provider(Arc<SharedSession>),
    Native(SharedWindow),
}

#[derive(Default)]
struct Queries {
    calls: HashSet<String>,
    observed: usize,
}

impl Queries {
    fn outcome(&self, complete: bool) -> (bool, String) {
        if complete && self.observed > 0 {
            (true, format!("共同调查完成（{} 次工作区查询），分叉执行", self.observed))
        } else {
            (false, "共同调查未取得材料，改为独立执行".into())
        }
    }
}

impl Discovery {
    pub(super) fn plan(batch: &Delegation) -> Option<Arc<Self>> {
        let question = batch.shared_context.as_deref()?.trim();
        let first = batch.tasks.first()?;
        if question.is_empty()
            || batch.tasks.len() < 2
            || batch
                .tasks
                .iter()
                .any(|t| t.resume_agent.is_some() || t.role != first.role)
        {
            return None;
        }
        // Public titles show where the branches diverge. Each role's private
        // instructions and verification remain in its own assignment.
        let titles: Vec<_> = batch.tasks.iter().map(|task| task.title.as_str()).collect();
        let goal = format!("{question}\n\nPlanned branches: {}", serde_json::json!(titles));
        let (leader, _) = watch::channel(None);
        Some(Arc::new(Self {
            phase: Mutex::new(Phase::Pending(goal)),
            leader,
        }))
    }

    pub(super) async fn join(
        &self,
        run: &RunContext,
        node: &AgentNode,
        binding: &RoleClient,
        executor: &mut Executor,
    ) -> Result<()> {
        // This lock belongs only to the current delegation. The first admitted
        // worker collects evidence; the others perform no inference yet.
        let mut phase = match self.phase.try_lock() {
            Ok(phase) => phase,
            Err(_) => {
                let mut leader_rx = self.leader.subscribe();
                let target = leader_rx.borrow_and_update().clone();
                let mut waiting = node.clone();
                waiting.set_waiting(AgentWaitReason::PeerDiscovery, target);
                run.save_node(&waiting).await?;
                let phase = {
                    let lock = self.phase.lock();
                    tokio::pin!(lock);
                    loop {
                        if waiting.wait_target.is_some() {
                            break lock.await;
                        }
                        tokio::select! {
                            guard = &mut lock => break guard,
                            changed = leader_rx.changed() => {
                                if changed.is_err() {
                                    break lock.await;
                                }
                                let leader = leader_rx.borrow_and_update().clone();
                                if leader.as_deref().is_some_and(|title| !title.trim().is_empty()) {
                                    waiting.set_waiting(AgentWaitReason::PeerDiscovery, leader);
                                    run.save_node(&waiting).await?;
                                }
                            }
                        }
                    }
                };
                run.save_node(node).await?;
                phase
            }
        };
        if let Phase::Pending(question) = &mut *phase {
            self.leader.send_replace(Some(node.title.clone()));
            let mut question = std::mem::take(question);
            if let Some(lang) = run.runner.store.preferred_user_language(run.task, &[]).await? {
                question.push_str(&format!("\n\nPreferred user language: {lang}."));
            }
            // If the leader is stopped mid-turn, a sibling can continue
            // independently without repeating the common phase.
            *phase = Phase::Independent;
            let mut scout = Executor::new(
                binding.client.clone(),
                binding.model.clone(),
                executor.workspace(),
                question.clone(),
                Vec::new(),
            )
            .with_context(run.runner.config.context.clone())
            .with_durable_context(run.runner.store.clone(), run.task, node.id);
            scout.model_limits = executor.model_limits;
            // The scout has no private messages, guidance or memory. These
            // enter each worker's own pipeline only after the split.
            let result = match binding.client.agent() {
                Some(client) => run.gather(node, client, &mut scout, &question).await,
                None => run.gather_native(node, binding, &mut scout, &question).await,
            };
            match result {
                Ok(Some(seed)) => {
                    let manifest = scout.evidence_manifest(
                        &format!("shared discovery by {}", binding.model.id),
                        usize::MAX,
                        24 * 1024,
                    );
                    *phase = Phase::Ready(Box::new(ReadyDiscovery {
                        seed: Some(seed),
                        model: binding.model.clone(),
                        binding: node.model_binding.clone(),
                        identity: binding.client.execution_identity(),
                        reads: scout.shared_reads()?,
                        manifest,
                    }));
                }
                Ok(None) => {}
                Err(OrchestratorError::Role(error)) if !error.budget_blocked => {
                    run.role_event(
                        node,
                        &binding.model,
                        RoleStatus::Failed,
                        "共同调查不可用，改为独立执行".into(),
                        TokenUsage::default(),
                    )
                    .await?;
                }
                Err(error) => return Err(error),
            }
        }
        if let Phase::Ready(ready) = &*phase {
            let ReadyDiscovery {
                seed,
                model,
                binding: assigned,
                identity,
                reads,
                manifest,
            } = ready.as_ref();
            let homogeneous = model == &binding.model
                && assigned == &node.model_binding
                && *identity == binding.client.execution_identity();
            if homogeneous {
                match seed {
                    Some(Seed::Provider(session)) => executor.inherit_discovery(session, reads)?,
                    Some(Seed::Native(window)) => executor.fork_discovery(window, reads).await?,
                    None => executor.inherit_evidence_manifest(manifest, reads)?,
                }
            } else {
                executor.inherit_evidence_manifest(manifest, reads)?;
            }
        }
        Ok(())
    }
}

impl RunContext {
    async fn observe_shared(
        &self,
        node: &AgentNode,
        scout: &mut Executor,
        queries: &mut Queries,
        call: FunctionCall,
        tools: &[Value],
    ) -> Result<AgentInput> {
        if call.call_id.trim().is_empty() || !queries.calls.insert(call.call_id.clone()) {
            return Err(RoleError::new("共同调查工具调用标识为空或重复").into());
        }
        self.check_budget().await?;
        self.check_request_admission()?;
        let (event, reply) = scout.discovery_tool(call, tools).await.map_err(RoleError::new)?;
        if matches!(&reply, AgentInput::ToolResult { is_error: false, .. }) {
            queries.observed += 1;
        }
        self.charge(TokenUsage::default(), 1).await?;
        self.emit(node.id, event.kind, event.intent).await?;
        if let Some(message) = self.activity_draft(node, scout).await {
            self.runner.store.append_chat(message).await?;
        }
        Ok(reply)
    }

    async fn gather(
        &self,
        node: &AgentNode,
        client: &dyn AgentClient,
        scout: &mut Executor,
        question: &str,
    ) -> Result<Option<Seed>> {
        let tuning = self.runner.store.tuning();
        let mut retry_budget = crate::llm::retry::RetryBudget::new(tuning);
        loop {
            self.check_request_admission()?;
            let request = scout.discovery_request(question);
            let tools = request.tools.clone();
            // Use the selected provider directly: branch guidance, memory,
            // private messages and goals enter only after the split.
            let seed = match client.start_shared(request).await {
                Ok(Some(seed)) => seed,
                Ok(None) => return Ok(None),
                Err(error) => {
                    let llm_err = crate::llm::agent_evidence::provider_error(error);
                    if let LlmError::Transient { kind, retry_after, detail } = llm_err {
                        if let Some(wait) =
                            retry_budget.next_wait(kind, retry_after, detail.as_deref())
                        {
                            tracing::warn!(
                                kind = %kind,
                                detail = detail.as_deref().unwrap_or(""),
                                retry = wait.attempt,
                                outage_probe = wait.outage_probe,
                                delay_ms = wait.delay.as_millis(),
                                "retrying shared discovery start after transient failure"
                            );
                            if !crate::llm::retry::sleep_for_retry(wait.delay).await {
                                return Err(OrchestratorError::PausedForUpdate);
                            }
                            continue;
                        }
                        return Err(RoleError::new(LlmError::transient_with_retry(kind, retry_after, detail).to_string()).into());
                    }
                    return Err(RoleError::new(llm_err.to_string()).into());
                }
            };
            self.role_event(
                node,
                scout.model(),
                RoleStatus::Running,
                "正在收集并行任务的共同材料".into(),
                TokenUsage::default(),
            )
            .await?;
            let mut queries = Queries::default();
            let mut retry_delay = None;
            loop {
                self.check_budget().await?;
                let polled = match seed.session.poll().await {
                    Ok(events) => events,
                    Err(error) => {
                        let llm_err = crate::llm::agent_evidence::provider_error(error);
                        if let LlmError::Transient { kind, retry_after, detail } = llm_err {
                            if queries.observed == 0 {
                                if let Some(wait) =
                                    retry_budget.next_wait(kind, retry_after, detail.as_deref())
                                {
                                    tracing::warn!(
                                        kind = %kind,
                                        detail = detail.as_deref().unwrap_or(""),
                                        retry = wait.attempt,
                                        outage_probe = wait.outage_probe,
                                        delay_ms = wait.delay.as_millis(),
                                        "retrying shared discovery after transient poll error"
                                    );
                                    retry_delay = Some(wait.delay);
                                    break;
                                }
                            }
                            return Err(RoleError::new(LlmError::transient_with_retry(kind, retry_after, detail).to_string()).into());
                        }
                        return Err(RoleError::new(llm_err.to_string()).into());
                    }
                };
                let mut events = polled.into_iter();
                while let Some(event) = events.next() {
                    match event {
                        AgentEvent::Text(_) | AgentEvent::Progress => {}
                        AgentEvent::Failed(reason) => return Err(RoleError::new(reason).into()),
                        AgentEvent::Transient {
                            kind,
                            message,
                            retry_after,
                        } => {
                            if queries.observed == 0 {
                                if let Some(wait) = retry_budget.next_wait(
                                    kind,
                                    retry_after,
                                    Some(message.as_str()),
                                ) {
                                    tracing::warn!(
                                        kind = %kind,
                                        detail = %message,
                                        retry = wait.attempt,
                                        outage_probe = wait.outage_probe,
                                        delay_ms = wait.delay.as_millis(),
                                        "retrying shared discovery after transient failure"
                                    );
                                    retry_delay = Some(wait.delay);
                                    break;
                                }
                            }
                            return Err(RoleError::new(
                                LlmError::transient_with_retry(kind, retry_after, Some(message))
                                    .to_string(),
                            )
                            .into());
                        }
                        AgentEvent::Finished { usage } => {
                            let usage = usage.unwrap_or_default();
                            self.charge(usage, 1).await?;
                            let (ready, label) = queries.outcome(events.len() == 0);
                            self.role_event(node, scout.model(), RoleStatus::Completed, label, usage).await?;
                            return Ok(ready.then(|| Seed::Provider(Arc::new(seed))));
                        }
                        AgentEvent::Tool(call) => {
                            let reply = self.observe_shared(node, scout, &mut queries, call, &tools).await?;
                            seed.session.input(reply).await.map_err(provider)?;
                        }
                    }
                }
                if retry_delay.is_some() {
                    break;
                }
            }
            if let Some(delay) = retry_delay {
                drop(seed);
                if !crate::llm::retry::sleep_for_retry(delay).await {
                    return Err(OrchestratorError::PausedForUpdate);
                }
                continue;
            }
        }
    }
}

fn provider(error: anyhow::Error) -> RoleError {
    RoleError::new(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_fresh_peers_with_an_explicit_shared_need_form_a_group() {
        let entry = json!({"role":"executor", "title":"one", "instruction":"read", "dod":{"criteria":[],"checks":[]}});
        let plan = |other: &serde_json::Value, text: &str| {
            Discovery::plan(&Delegation {
                tasks: serde_json::from_value(json!([entry, other])).unwrap(),
                shared_context: Some(text.into()),
            })
        };
        assert!(plan(&entry, "same files").is_some());
        assert!(plan(&entry, "  ").is_none());
        assert!(Discovery::plan(&Delegation {
            tasks: vec![serde_json::from_value(entry.clone()).unwrap()],
            shared_context: Some("single".into()),
        })
        .is_none());
        for (key, value) in [
            ("role", json!("technical")),
            ("resume_agent", json!(AgentId::new())),
        ] {
            let mut other = entry.clone();
            other[key] = value;
            assert!(plan(&other, "same files").is_none());
        }
        for (key, value) in [
            ("model", json!("other")),
            ("reasoning_effort", json!("high")),
            ("economy", json!(true)),
        ] {
            let mut other = entry.clone();
            other[key] = value;
            assert!(
                plan(&other, "same files").is_some(),
                "heterogeneous peers of the same role should share discovery via EvidenceManifest"
            );
        }
    }
}
