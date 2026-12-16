//! A delegation may nominate a shared investigation. One of its children
//! performs it; siblings join the same native checkpoint, never a transcript
//! synthesized from the operation log.
use super::*;
use crate::executor::SharedReads;
use polaris_plugin_sdk::agent::{AgentClient, AgentEvent, AgentInput, SharedSession};
use std::collections::HashSet;

pub(super) struct Discovery(Mutex<Phase>);
enum Phase {
    Pending(String),
    Independent,
    Ready { seed: Arc<SharedSession>, model: ModelId, reads: SharedReads },
}

impl Discovery {
    pub(super) fn plan(batch: &Delegation) -> Option<Arc<Self>> {
        let question = batch.shared_context.as_deref()?.trim();
        let first = batch.tasks.first()?;
        if question.is_empty()
            || batch.tasks.len() < 2
            || batch.tasks.iter().any(|t| {
                t.resume_agent.is_some()
                    || t.role != first.role
                    || t.model != first.model
                    || t.reasoning_effort != first.reasoning_effort
            })
        {
            return None;
        }
        // Public titles show where the branches diverge. Each role's private
        // instructions and verification remain in its own assignment.
        let titles: Vec<_> = batch.tasks.iter().map(|task| task.title.as_str()).collect();
        let goal = format!("{question}\n\nPlanned branches: {}", serde_json::json!(titles));
        Some(Arc::new(Self(Mutex::new(Phase::Pending(goal)))))
    }

    pub(super) async fn join(
        &self,
        run: &RunContext,
        node: &AgentNode,
        binding: &RoleClient,
        executor: &mut Executor,
    ) -> Result<()> {
        let Some(client) = binding.client.agent() else {
            return Ok(());
        };
        // This lock belongs only to the current delegation. The first admitted
        // worker collects evidence; the others perform no inference yet.
        let mut phase = match self.0.try_lock() {
            Ok(phase) => phase,
            Err(_) => {
                let mut waiting = node.clone();
                waiting.status = AgentStatus::Waiting;
                run.save_node(&waiting).await?;
                let phase = self.0.lock().await;
                run.save_node(node).await?;
                phase
            }
        };
        if let Phase::Pending(question) = &mut *phase {
            let question = std::mem::take(question);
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
            match run.gather(node, client, &mut scout, &question).await {
                Ok(next) => *phase = next,
                Err(OrchestratorError::Role(_)) => {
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
        if let Phase::Ready { seed, model, reads } = &*phase {
            if model == &binding.model {
                executor.inherit_discovery(seed, reads)?;
            }
        }
        Ok(())
    }
}

impl RunContext {
    async fn gather(
        &self,
        node: &AgentNode,
        client: &dyn AgentClient,
        scout: &mut Executor,
        question: &str,
    ) -> Result<Phase> {
        self.check_request_admission()?;
        let request = scout.discovery_request(question);
        let tools = request.tools.clone();
        // Use the selected provider directly: branch guidance, memory,
        // private messages and goals enter only after the split.
        let Some(seed) = client.start_shared(request).await.map_err(provider)? else {
            return Ok(Phase::Independent);
        };
        self.role_event(
            node,
            scout.model(),
            RoleStatus::Running,
            "正在收集并行任务的共同材料".into(),
            TokenUsage::default(),
        )
        .await?;
        let mut calls = HashSet::new();
        let mut observed = 0;
        loop {
            self.check_budget().await?;
            let mut events = seed.session.poll().await.map_err(provider)?.into_iter();
            while let Some(event) = events.next() {
                match event {
                    AgentEvent::Text(_) => {}
                    AgentEvent::Failed(reason) => return Err(RoleError::new(reason).into()),
                    AgentEvent::Finished { usage } => {
                        let usage = usage.unwrap_or_default();
                        self.charge(usage, 1).await?;
                        let ready = observed > 0 && events.len() == 0;
                        let label = if ready {
                            format!("共同调查完成（{observed} 次工作区查询），分叉执行")
                        } else {
                            "共同调查未取得材料，改为独立执行".into()
                        };
                        self.role_event(node, scout.model(), RoleStatus::Completed, label, usage).await?;
                        return if ready {
                            Ok(Phase::Ready {
                                seed: Arc::new(seed),
                                model: scout.model().clone(),
                                reads: scout.shared_reads()?,
                            })
                        } else {
                            Ok(Phase::Independent)
                        };
                    }
                    AgentEvent::Tool(call) => {
                        if call.call_id.trim().is_empty() || !calls.insert(call.call_id.clone()) {
                            return Err(RoleError::new("共同调查工具调用标识为空或重复").into());
                        }
                        self.check_budget().await?;
                        self.check_request_admission()?;
                        let (event, reply) =
                            scout.discovery_tool(call, &tools).await.map_err(RoleError::new)?;
                        if matches!(&reply, AgentInput::ToolResult { is_error: false, .. }) {
                            observed += 1;
                        }
                        self.charge(TokenUsage::default(), 1).await?;
                        self.emit(node.id, event.kind, event.intent).await?;
                        if let Some(message) = self.activity_draft(node, scout).await {
                            self.runner.store.append_chat(message).await?;
                        }
                        seed.session.input(reply).await.map_err(provider)?;
                    }
                }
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
            ("model", json!("other")),
            ("reasoning_effort", json!("high")),
        ] {
            let mut other = entry.clone();
            other[key] = value;
            assert!(plan(&other, "same files").is_none());
        }
    }
}
