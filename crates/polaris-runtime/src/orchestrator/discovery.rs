//! A delegation may nominate a shared investigation. One of its children
//! performs it; siblings join the same native checkpoint, never a transcript
//! synthesized from the operation log.
use super::*;
#[cfg(test)]
use crate::executor::Delegation;
use crate::executor::{EvidenceManifest, SharedReads};
use crate::llm::{durable::SharedWindow, FunctionCall, LlmError};
use polaris_plugin_sdk::agent::{AgentClient, AgentEvent, AgentInput, SharedSession};
use serde_json::Value;
use std::collections::HashSet;

mod native;

pub(super) struct Discovery {
    phase: Mutex<Phase>,
    leader: watch::Sender<Option<String>>,
    remaining: std::sync::atomic::AtomicUsize,
}
struct ReadyDiscovery {
    seed: Option<Seed>,
    client: Arc<dyn LlmClient>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiscoveryGroupKey {
    pub role: AgentRole,
    pub binding: Option<RoleSettings>,
}

pub(super) struct DiscoveryCandidate<'a> {
    pub title: &'a str,
    pub fresh: bool,
    pub key: DiscoveryGroupKey,
}

pub(super) struct DiscoveryPlan {
    pub groups: Vec<Option<Arc<Discovery>>>,
    #[allow(dead_code)]
    pub group_count: usize,
    #[allow(dead_code)]
    pub grouped_tasks: usize,
    #[allow(dead_code)]
    pub skipped_reason: Option<&'static str>,
}

impl Discovery {
    /// Guard for direct parent-to-child native forking: never make the parent
    /// pre-read shared material on behalf of children; only permit direct
    /// parent forking when the parent already holds an authorized, clean prefix
    /// in the exact same physical cache domain (role, model binding, provider
    /// execution identity) and the shared prefix contains no private steering.
    #[allow(dead_code)]
    pub(super) fn can_direct_fork_parent(
        parent_has_authorized_shared_prefix: bool,
        parent_has_private_guidance: bool,
        parent_key: &DiscoveryGroupKey,
        child_key: &DiscoveryGroupKey,
        parent_identity: Option<u64>,
        child_identity: Option<u64>,
    ) -> bool {
        parent_has_authorized_shared_prefix
            && !parent_has_private_guidance
            && parent_key == child_key
            && parent_identity.is_some()
            && parent_identity == child_identity
    }

    /// Partition a delegation batch into shared discovery subgroups:
    /// 1. Homogeneous subgroups of 2+ fresh peers sharing the same role and
    ///    resolved model binding get their own native KV-cache / prefix fork.
    /// 2. Remaining ungrouped fresh peers of the same role (2+) form a
    ///    cross-model / cross-agent subgroup sharing via `EvidenceManifest`.
    pub(super) fn plan_groups(
        shared_context: Option<&str>,
        candidates: &[DiscoveryCandidate<'_>],
    ) -> DiscoveryPlan {
        let len = candidates.len();
        let Some(question) = shared_context.map(str::trim).filter(|q| !q.is_empty()) else {
            return DiscoveryPlan {
                groups: vec![None; len],
                group_count: 0,
                grouped_tasks: 0,
                skipped_reason: Some("no_shared_context"),
            };
        };
        if len < 2 {
            return DiscoveryPlan {
                groups: vec![None; len],
                group_count: 0,
                grouped_tasks: 0,
                skipped_reason: Some("single_task"),
            };
        }
        let mut buckets: Vec<(&DiscoveryGroupKey, Vec<usize>)> = Vec::new();
        let mut fresh_count = 0usize;
        for (idx, candidate) in candidates.iter().enumerate() {
            if !candidate.fresh {
                continue;
            }
            fresh_count += 1;
            if let Some((_, indices)) = buckets.iter_mut().find(|(key, _)| **key == candidate.key) {
                indices.push(idx);
            } else {
                buckets.push((&candidate.key, vec![idx]));
            }
        }
        let mut groups = vec![None; len];
        let mut group_count = 0usize;
        let mut grouped_tasks = 0usize;
        let mut leftover_by_role: Vec<(AgentRole, Vec<usize>)> = Vec::new();
        let make_group = |indices: &[usize]| {
            // Public titles show where the branches diverge. Each role's private
            // instructions and verification remain in its own assignment.
            let titles: Vec<_> = indices.iter().map(|&idx| candidates[idx].title).collect();
            let goal = format!("{question}\n\nPlanned branches: {}", serde_json::json!(titles));
            let (leader, _) = watch::channel(None);
            Arc::new(Self {
                phase: Mutex::new(Phase::Pending(goal)),
                leader,
                remaining: std::sync::atomic::AtomicUsize::new(indices.len()),
            })
        };
        for (key, indices) in buckets {
            if indices.len() >= 2 {
                let discovery = make_group(&indices);
                for idx in &indices {
                    groups[*idx] = Some(Arc::clone(&discovery));
                }
                group_count += 1;
                grouped_tasks += indices.len();
            } else if let Some((_, role_indices)) =
                leftover_by_role.iter_mut().find(|(role, _)| *role == key.role)
            {
                role_indices.extend(indices);
            } else {
                leftover_by_role.push((key.role, indices));
            }
        }
        // Remaining heterogeneous peers of the same role (2+) share discovery
        // via structured EvidenceManifest + SHA-256 file locks.
        for (_, indices) in leftover_by_role {
            if indices.len() < 2 {
                continue;
            }
            let discovery = make_group(&indices);
            for idx in &indices {
                groups[*idx] = Some(Arc::clone(&discovery));
            }
            group_count += 1;
            grouped_tasks += indices.len();
        }
        let skipped_reason = if group_count > 0 {
            None
        } else if fresh_count < 2 {
            Some("fewer_than_two_fresh_tasks")
        } else {
            Some("no_same_role_subgroup")
        };
        DiscoveryPlan {
            groups,
            group_count,
            grouped_tasks,
            skipped_reason,
        }
    }

    #[cfg(test)]
    pub(super) fn plan(batch: &Delegation) -> DiscoveryPlan {
        let candidates: Vec<_> = batch
            .tasks
            .iter()
            .map(|task| {
                let model_override = task.model.clone().unwrap_or_default();
                DiscoveryCandidate {
                    title: task.title.as_str(),
                    fresh: task.resume_agent.is_none(),
                    key: DiscoveryGroupKey {
                        role: AgentRole::from(task.role),
                        binding: Some(RoleSettings {
                            profile_id: String::new(),
                            model_override,
                            reasoning_effort: task.reasoning_effort.clone(),
                        }),
                    },
                }
            })
            .collect();
        Self::plan_groups(batch.shared_context.as_deref(), &candidates)
    }

    pub(super) async fn join(
        &self,
        run: &RunContext,
        node: &AgentNode,
        binding: &RoleClient,
        executor: &mut Executor,
        cancel: &CancellationToken,
        updating: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        // This lock belongs only to the current delegation. The first admitted
        // worker collects evidence; the others suspend in Idle and respond to
        // P0 cancellation or service updates immediately.
        let mut phase = match self.phase.try_lock() {
            Ok(phase) => phase,
            Err(_) => {
                let mut idle_node = node.clone();
                idle_node.status = AgentStatus::Idle;
                run.save_node(&idle_node).await?;
                let phase = {
                    let lock = self.phase.lock();
                    tokio::pin!(lock);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(OrchestratorError::Cancelled),
                        _ = async {
                            loop {
                                if *updating.borrow() {
                                    break;
                                }
                                if updating.changed().await.is_err() {
                                    std::future::pending::<()>().await;
                                }
                            }
                        } => return Err(OrchestratorError::PausedForUpdate),
                        guard = &mut lock => guard,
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
                    let reads = scout.shared_reads()?;
                    let manifest = scout.evidence_manifest(
                        &format!("shared discovery by {}", binding.model.id),
                        usize::MAX,
                        24 * 1024,
                    );
                    tracing::info!(
                        task = %run.task,
                        agent = %node.id,
                        title = %node.title,
                        model = %binding.model.id,
                        effort = %binding.model.effort.as_str(),
                        shared_reads = reads.len(),
                        "shared discovery leader completed"
                    );
                    *phase = Phase::Ready(Box::new(ReadyDiscovery {
                        seed: Some(seed),
                        client: binding.client.clone(),
                        model: binding.model.clone(),
                        binding: node.model_binding.clone(),
                        identity: binding.client.execution_identity(),
                        reads,
                        manifest,
                    }));
                }
                Ok(None) => {
                    tracing::info!(
                        task = %run.task,
                        agent = %node.id,
                        title = %node.title,
                        model = %binding.model.id,
                        reason = "no_shared_seed",
                        "shared discovery fell back to independent execution"
                    );
                }
                Err(OrchestratorError::Role(error)) if !error.budget_blocked => {
                    tracing::warn!(
                        task = %run.task,
                        agent = %node.id,
                        title = %node.title,
                        model = %binding.model.id,
                        error = %error,
                        reason = "scout_failed",
                        "shared discovery failed; falling back to independent execution"
                    );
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
                client: _,
            } = ready.as_ref();
            let homogeneous = model == &binding.model
                && assigned == &node.model_binding
                && *identity == binding.client.execution_identity();
            if homogeneous {
                tracing::info!(
                    task = %run.task,
                    agent = %node.id,
                    title = %node.title,
                    model = %binding.model.id,
                    effort = %binding.model.effort.as_str(),
                    shared_reads = reads.len(),
                    mode = "native_fork",
                    "joined shared discovery fork"
                );
                match seed {
                    Some(Seed::Provider(session)) => executor.inherit_discovery(session, reads)?,
                    Some(Seed::Native(window)) => executor.fork_discovery(window, reads).await?,
                    None => executor.inherit_evidence_manifest(manifest, reads)?,
                }
            } else {
                tracing::info!(
                    task = %run.task,
                    agent = %node.id,
                    title = %node.title,
                    leader_model = %model.id,
                    actual_model = %binding.model.id,
                    shared_reads = reads.len(),
                    mode = "evidence_manifest",
                    "joined cross-model shared discovery via evidence manifest"
                );
                executor.inherit_evidence_manifest(manifest, reads)?;
            }
        }
        Ok(())
    }

    pub(super) async fn release_peer(&self) {
        if self
            .remaining
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
            == 1
        {
            self.finish().await;
        }
    }

    pub(super) async fn finish(&self) {
        let to_forget = {
            let mut phase = self.phase.lock().await;
            if let Phase::Ready(ready) = &mut *phase {
                if let Some(Seed::Provider(session)) = ready.seed.take() {
                    Some((ready.client.clone(), session.id.clone()))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((client, seed_id)) = to_forget {
            if let Some(agent) = client.agent() {
                if let Err(error) = agent.forget(&seed_id).await {
                    tracing::debug!(
                        %error,
                        seed_id,
                        "failed to forget shared discovery checkpoint on batch finish"
                    );
                }
            }
        }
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
            enum SeedLoopOutcome {
                Ready,
                NotReady,
                Retry(std::time::Duration),
            }
            let seed_id = seed.id.clone();
            let step_result: Result<SeedLoopOutcome> = async {
                self.role_event(
                    node,
                    scout.model(),
                    RoleStatus::Running,
                    "正在收集并行任务的共同材料".into(),
                    TokenUsage::default(),
                )
                .await?;
                let mut queries = Queries::default();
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
                                        return Ok(SeedLoopOutcome::Retry(wait.delay));
                                    }
                                }
                                return Err(RoleError::new(
                                    LlmError::transient_with_retry(kind, retry_after, detail)
                                        .to_string(),
                                )
                                .into());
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
                                        return Ok(SeedLoopOutcome::Retry(wait.delay));
                                    }
                                }
                                return Err(RoleError::new(
                                    LlmError::transient_with_retry(
                                        kind,
                                        retry_after,
                                        Some(message),
                                    )
                                    .to_string(),
                                )
                                .into());
                            }
                            AgentEvent::Finished { usage } => {
                                let usage = usage.unwrap_or_default();
                                self.charge(usage, 1).await?;
                                let (ready, label) = queries.outcome(events.len() == 0);
                                self.role_event(
                                    node,
                                    scout.model(),
                                    RoleStatus::Completed,
                                    label,
                                    usage,
                                )
                                .await?;
                                return Ok(if ready {
                                    SeedLoopOutcome::Ready
                                } else {
                                    SeedLoopOutcome::NotReady
                                });
                            }
                            AgentEvent::Tool(call) => {
                                let reply = self
                                    .observe_shared(node, scout, &mut queries, call, &tools)
                                    .await?;
                                seed.session.input(reply).await.map_err(provider)?;
                            }
                        }
                    }
                }
            }
            .await;

            match step_result {
                Ok(SeedLoopOutcome::Ready) => return Ok(Some(Seed::Provider(Arc::new(seed)))),
                Ok(SeedLoopOutcome::NotReady) => {
                    drop(seed);
                    if let Err(error) = client.forget(&seed_id).await {
                        tracing::debug!(
                            %error,
                            seed_id,
                            "failed to forget non-ready shared discovery checkpoint"
                        );
                    }
                    return Ok(None);
                }
                Ok(SeedLoopOutcome::Retry(delay)) => {
                    drop(seed);
                    if let Err(error) = client.forget(&seed_id).await {
                        tracing::debug!(
                            %error,
                            seed_id,
                            "failed to forget retried shared discovery checkpoint"
                        );
                    }
                    if !crate::llm::retry::sleep_for_retry(delay).await {
                        return Err(OrchestratorError::PausedForUpdate);
                    }
                    continue;
                }
                Err(error) => {
                    drop(seed);
                    if let Err(forget_err) = client.forget(&seed_id).await {
                        tracing::debug!(
                            error = %forget_err,
                            seed_id,
                            "failed to forget failed shared discovery checkpoint"
                        );
                    }
                    return Err(error);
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
                auto_merge: true,
            })
        };
        let matched = plan(&entry, "same files");
        assert_eq!(matched.group_count, 1);
        assert_eq!(matched.grouped_tasks, 2);
        assert!(matched.skipped_reason.is_none());
        assert!(Arc::ptr_eq(
            matched.groups[0].as_ref().unwrap(),
            matched.groups[1].as_ref().unwrap()
        ));

        let blank = plan(&entry, "  ");
        assert_eq!(blank.group_count, 0);
        assert_eq!(blank.skipped_reason, Some("no_shared_context"));

        let single = Discovery::plan(&Delegation {
            tasks: vec![serde_json::from_value(entry.clone()).unwrap()],
            shared_context: Some("single".into()),
            auto_merge: true,
        });
        assert_eq!(single.group_count, 0);
        assert_eq!(single.skipped_reason, Some("single_task"));

        for (key, value) in [
            ("role", json!("technical")),
            ("resume_agent", json!(AgentId::new())),
        ] {
            let mut other = entry.clone();
            other[key] = value;
            let mismatched = plan(&other, "same files");
            assert_eq!(mismatched.group_count, 0, "expected no group for mismatch on {key}");
            assert!(mismatched.groups.iter().all(Option::is_none));
        }
        for (key, value) in [
            ("model", json!("other")),
            ("reasoning_effort", json!("high")),
        ] {
            let mut other = entry.clone();
            other[key] = value;
            let cross_model = plan(&other, "same files");
            assert_eq!(
                cross_model.group_count, 1,
                "heterogeneous peers of the same role should share discovery via EvidenceManifest ({key})"
            );
            assert!(Arc::ptr_eq(
                cross_model.groups[0].as_ref().unwrap(),
                cross_model.groups[1].as_ref().unwrap()
            ));
        }
    }

    #[test]
    fn mixed_batch_forms_shared_discovery_subgroups_for_each_homogeneous_pair() {
        let worker_a = json!({"role":"executor", "title":"worker-a", "model":"fast-worker", "instruction":"read", "dod":{"criteria":[],"checks":[]}});
        let worker_b = json!({"role":"executor", "title":"worker-b", "model":"fast-worker", "instruction":"read", "dod":{"criteria":[],"checks":[]}});
        let main_a = json!({"role":"executor", "title":"main-a", "instruction":"read", "dod":{"criteria":[],"checks":[]}});
        let main_b = json!({"role":"executor", "title":"main-b", "instruction":"read", "dod":{"criteria":[],"checks":[]}});
        let tech = json!({"role":"technical", "title":"tech", "instruction":"plan", "dod":{"criteria":[],"checks":[]}});
        let resumed = json!({"role":"executor", "title":"resumed", "model":"fast-worker", "resume_agent":AgentId::new(), "instruction":"continue", "dod":{"criteria":[],"checks":[]}});

        // 2x fast-worker + 1x Main + 1x Tech + 1x Resumed -> only the 2 fresh fast-worker tasks share a scout.
        let mixed = Discovery::plan(&Delegation {
            tasks: serde_json::from_value(json!([worker_a, main_a, worker_b, tech, resumed])).unwrap(),
            shared_context: Some("Inspect shared modules".into()), auto_merge: true });
        assert_eq!(mixed.group_count, 1);
        assert_eq!(mixed.grouped_tasks, 2);
        assert!(mixed.skipped_reason.is_none());
        assert!(mixed.groups[0].is_some());
        assert!(mixed.groups[1].is_none());
        assert!(mixed.groups[2].is_some());
        assert!(mixed.groups[3].is_none());
        assert!(mixed.groups[4].is_none());
        assert!(Arc::ptr_eq(
            mixed.groups[0].as_ref().unwrap(),
            mixed.groups[2].as_ref().unwrap()
        ));
        let Phase::Pending(goal) = &*mixed.groups[0].as_ref().unwrap().phase.try_lock().unwrap() else {
            panic!("expected pending shared discovery goal");
        };
        assert!(goal.contains(r#"["worker-a","worker-b"]"#));
        assert!(!goal.contains("main-a"));

        // 2x fast-worker + 2x Main -> two independent shared discovery groups.
        let two_groups = Discovery::plan(&Delegation {
            tasks: serde_json::from_value(json!([worker_a, main_a, worker_b, main_b])).unwrap(),
            shared_context: Some("Inspect shared modules".into()), auto_merge: true });
        assert_eq!(two_groups.group_count, 2);
        assert_eq!(two_groups.grouped_tasks, 4);
        assert!(Arc::ptr_eq(
            two_groups.groups[0].as_ref().unwrap(),
            two_groups.groups[2].as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            two_groups.groups[1].as_ref().unwrap(),
            two_groups.groups[3].as_ref().unwrap()
        ));
        assert!(!Arc::ptr_eq(
            two_groups.groups[0].as_ref().unwrap(),
            two_groups.groups[1].as_ref().unwrap()
        ));
    }

    #[test]
    fn direct_parent_fork_requires_authorized_clean_prefix_and_matching_physical_domain() {
        let same = DiscoveryGroupKey {
            role: AgentRole::Executor,
            binding: Some(RoleSettings {
                profile_id: "p1".into(),
                model_override: "gpt-5.4".into(),
                reasoning_effort: None,
            }),
        };
        let different = DiscoveryGroupKey {
            role: AgentRole::Executor,
            binding: Some(RoleSettings {
                profile_id: "p1".into(),
                model_override: "claude-sonnet-4".into(),
                reasoning_effort: None,
            }),
        };
        assert!(Discovery::can_direct_fork_parent(
            true,
            false,
            &same,
            &same,
            Some(42),
            Some(42)
        ));
        assert!(!Discovery::can_direct_fork_parent(
            false,
            false,
            &same,
            &same,
            Some(42),
            Some(42)
        ));
        assert!(!Discovery::can_direct_fork_parent(
            true,
            true,
            &same,
            &same,
            Some(42),
            Some(42)
        ));
        assert!(!Discovery::can_direct_fork_parent(
            true,
            false,
            &same,
            &different,
            Some(42),
            Some(42)
        ));
        assert!(!Discovery::can_direct_fork_parent(
            true,
            false,
            &same,
            &same,
            Some(42),
            Some(99)
        ));
        assert!(!Discovery::can_direct_fork_parent(
            true,
            false,
            &same,
            &same,
            None,
            None
        ));
    }
}
