//! Command-tree execution, speculation and serial integration.
use super::*;

struct RejectedDelivery {
    diff: Option<String>,
    summary: String,
    tool_output: Vec<String>,
    reason: String,
    user_seq: u64,
}
impl RunContext {
    pub(super) fn node<'a>(
        self: &'a Arc<Self>,
        mut node: AgentNode,
        workspace: PathBuf,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            node.status = AgentStatus::Running;
            self.save_node(&node).await?;
            let result = self.node_inner(&mut node, workspace).await;
            match &result {
                Ok(summary) => {
                    node.status = AgentStatus::Succeeded;
                    node.result = summary.clone();
                }
                Err(OrchestratorError::Cancelled | OrchestratorError::BudgetExhausted) => {
                    node.status = AgentStatus::Cancelled
                }
                Err(e) => {
                    node.status = AgentStatus::Failed;
                    node.result = crate::memory::scrub(&e.to_string());
                }
            }
            self.save_node(&node).await?;
            result
        })
    }
    async fn node_inner(
        self: &Arc<Self>,
        node: &mut AgentNode,
        workspace: PathBuf,
    ) -> Result<String> {
        let git = GitOps::new(&workspace);
        let baseline = git.head_sha()?;
        let binding = self.runner.binding(node.role);
        let mut sandbox = self.runner.config.sandbox.clone();
        sandbox.workspace = workspace.clone();
        let mut executor = Executor::new(
            self.runner.client(self.task, node),
            binding.model.clone(),
            Sandbox::new(sandbox.clone()),
            node.instruction.clone(),
            node.dod.criteria.clone(),
        )
        .with_context(self.runner.config.context.clone(), binding.client.clone());
        if node.role != AgentRole::Executor {
            executor = executor.as_controller();
        }
        let mut telemetry =
            Telemetry::new(self.task, EventSeq::ZERO, self.runner.config.rule_config);
        let mut pending: Option<PendingReview> = None;
        let mut node_steps = 0_u64;
        let mut revisions = 0_u64;
        let has_explicit_acceptance = !node.dod.criteria.is_empty() || !node.dod.checks.is_empty();
        let mut rejected: Option<RejectedDelivery> = None;
        loop {
            self.check_budget().await?;
            self.process_chat().await?;
            let user_seq = self.runner.store.latest_user_message(self.task).await?;
            self.role_event(
                node,
                RoleStatus::Running,
                "执行下一步".into(),
                TokenUsage::default(),
            )
            .await?;
            enum Next {
                Step(crate::executor::Result<String>),
                Review(Review, String, ExecutionCheckpoint),
            }
            let mut delayed_instruction = None;
            let next = {
                let step = executor.step();
                tokio::pin!(step);
                self.wait(async {
                    loop {
                        let ready = if let Some(p) = &mut pending {
                            tokio::select! { biased;
                                result = &mut p.future => Some(result),
                                result = &mut step => return Ok(Next::Step(result)),
                            }
                        } else {
                            return Ok(Next::Step(step.await));
                        };
                        let review = ready.unwrap()?;
                        let p = pending.take().unwrap();
                        if self.runner.store.latest_user_message(self.task).await?
                            != review.user_seq
                        {
                            continue;
                        }
                        match review.decision.level {
                            InterventionLevel::Allow => {}
                            InterventionLevel::Remind => {
                                delayed_instruction = Some(
                                    review
                                        .decision
                                        .instruction
                                        .unwrap_or(review.decision.rationale),
                                )
                            }
                            InterventionLevel::Correct | InterventionLevel::Terminate => {
                                return Ok(Next::Review(review, p.sha, p.checkpoint))
                            }
                        }
                        // An allow/reminder must not cancel an in-flight model or tool operation.
                    }
                })
                .await?
            };
            let tokens = executor.take_usage();
            self.charge(tokens, 0).await?;
            let line = match next {
                Next::Review(review, sha, checkpoint) => {
                    if self.runner.store.latest_user_message(self.task).await? != review.user_seq {
                        continue;
                    }
                    match review.decision.level {
                        InterventionLevel::Allow => {}
                        InterventionLevel::Remind => executor.inject_intervention(
                            review
                                .decision
                                .instruction
                                .unwrap_or(review.decision.rationale),
                        ),
                        InterventionLevel::Correct => {
                            // Drop the in-flight action before restoring both files and model history.
                            git.rollback_speculation(&sha)?;
                            executor.rewind(&checkpoint);
                            executor.inject_intervention(
                                review
                                    .decision
                                    .instruction
                                    .unwrap_or(review.decision.rationale),
                            );
                            self.emit(
                                node.id,
                                EventKind::InterventionApplied {
                                    decision_id: review.decision.id.0,
                                },
                                None,
                            )
                            .await?;
                        }
                        InterventionLevel::Terminate => {
                            git.rollback_speculation(&sha)?;
                            return Err(OrchestratorError::Incomplete(review.decision.rationale));
                        }
                    }
                    continue;
                }
                Next::Step(result) => result.map_err(|e| RoleError {
                    message: e.to_string(),
                    usage: TokenUsage::default(),
                })?,
            };
            if let Some(instruction) = delayed_instruction {
                executor.inject_intervention(instruction);
            }
            self.charge(TokenUsage::default(), 1).await?;
            node_steps += 1;
            self.role_event(node, RoleStatus::Completed, "执行步骤完成".into(), tokens)
                .await?;
            if let Some((kind, text)) = executor.latest_chat() {
                self.runner
                    .store
                    .role_message(
                        self.task,
                        node.id,
                        node.parent_id.into_iter().collect(),
                        kind,
                        text,
                        None,
                    )
                    .await?;
            }
            if self.memory_enabled().await {
                if let Some((text, truncated)) = executor.latest_evidence() {
                    self.runner
                        .store
                        .memory_evidence_bounded(self.task, "tool_observation", &text, truncated)
                        .await?;
                }
            }
            let mut completion = None;
            let mut anomaly = false;
            for event in telemetry.ingest_line(&line)?.events {
                if let EventKind::ExecutorExited { reason, .. } = &event.kind {
                    completion = Some(reason.clone());
                }
                if matches!(event.kind, EventKind::AnomalySignal { .. }) {
                    anomaly = true;
                }
                self.emit(node.id, event.kind, event.executor_intent)
                    .await?;
            }
            if let Some(tasks) = executor.delegated_tasks() {
                // Review snapshots are complete before a new command-tree generation is launched.
                if let Some(p) = pending.take() {
                    let review = self.wait(p.future).await?;
                    if review.user_seq == self.runner.store.latest_user_message(self.task).await?
                        && matches!(
                            review.decision.level,
                            InterventionLevel::Correct | InterventionLevel::Terminate
                        )
                    {
                        if review.decision.level == InterventionLevel::Terminate {
                            git.rollback_speculation(&p.sha)?;
                            return Err(OrchestratorError::Incomplete(review.decision.rationale));
                        }
                        git.rollback_speculation(&p.sha)?;
                        executor.rewind(&p.checkpoint);
                        executor.inject_intervention(
                            review
                                .decision
                                .instruction
                                .unwrap_or(review.decision.rationale),
                        );
                        continue;
                    }
                }
                git.checkpoint("polaris: before delegation")?;
                node.status = AgentStatus::Waiting;
                self.save_node(node).await?;
                let result = self.delegate(node, &workspace, tasks).await?;
                node.status = AgentStatus::Running;
                self.save_node(node).await?;
                executor.finish_delegation(result);
            }
            if git.has_conflicts()? {
                executor.inject_intervention(
                    "先解决实际合并冲突，git add 标记已解决，再继续或提出完成。".into(),
                );
                continue;
            }
            if let Some(summary) = completion {
                // Acceptance is the barrier: no mutation may run concurrently with checks.
                if let Some(p) = pending.take() {
                    let review = self.wait(p.future).await?;
                    if review.user_seq == self.runner.store.latest_user_message(self.task).await?
                        && review.decision.level == InterventionLevel::Correct
                    {
                        git.rollback_speculation(&p.sha)?;
                        executor.rewind(&p.checkpoint);
                        executor.inject_intervention(
                            review
                                .decision
                                .instruction
                                .unwrap_or(review.decision.rationale),
                        );
                        continue;
                    }
                    if review.user_seq == self.runner.store.latest_user_message(self.task).await?
                        && review.decision.level == InterventionLevel::Terminate
                    {
                        git.rollback_speculation(&p.sha)?;
                        return Err(OrchestratorError::Incomplete(review.decision.rationale));
                    }
                }
                let evidence = git.workspace_evidence(&baseline)?;
                let tool_output = if evidence.is_some() || has_explicit_acceptance {
                    self.runner
                        .store
                        .recent_tool_output(self.task, node.id)
                        .await?
                } else {
                    Vec::new()
                };
                let outcome = if evidence.is_some() || has_explicit_acceptance {
                    if let Some(previous) = &rejected {
                        if previous.diff == evidence
                            && previous.summary == summary
                            && previous.tool_output == tool_output
                            && previous.user_seq == user_seq
                            && self.runner.store.latest_user_message(self.task).await? == user_seq
                        {
                            return Err(OrchestratorError::Incomplete(previous.reason.clone()));
                        }
                    }
                    let quality = self.quality_node().await?;
                    let mut qa = QualityGate::new(
                        self.runner.client(self.task, &quality),
                        self.runner.config.quality_gate.model.clone(),
                    )
                    .with_chat(self.runner.store.clone(), quality.id, node.id);
                    if let Some(memory) = &self.runner.memory {
                        qa = qa.with_memory(memory.clone());
                    }
                    let execution_events: Vec<_> = self
                        .runner
                        .store
                        .events_after(self.task, EventSeq::ZERO)
                        .await?
                        .into_iter()
                        .filter(|e| {
                            e.agent_id == Some(node.id)
                                && !matches!(
                                    e.kind,
                                    EventKind::RoleActivity { .. }
                                        | EventKind::AgentChanged { .. }
                                        | EventKind::ExecutorExited { .. }
                                )
                        })
                        .collect();
                    let outcome = self
                        .call(
                            &quality,
                            "运行验收命令并检查实际变更",
                            qa.evaluate(
                                self.task,
                                &Sandbox::new(sandbox.clone()),
                                crate::qa::AcceptanceEvidence {
                                    goal: &node.instruction,
                                    dod: &node.dod,
                                    proposal: &summary,
                                    workspace_diff: evidence.as_deref(),
                                    tool_output: &tool_output,
                                    events: &execution_events,
                                },
                            ),
                        )
                        .await?;
                    Some(outcome)
                } else {
                    None
                };
                if self.runner.store.latest_user_message(self.task).await? != user_seq {
                    continue;
                }
                if node.parent_id.is_none() {
                    *self.last_qa.lock().await = outcome.clone();
                }
                if outcome.as_ref().is_none_or(|outcome| outcome.passed) {
                    self.process_chat().await?;
                    if self.runner.store.latest_user_message(self.task).await? != user_seq {
                        continue;
                    }
                    git.checkpoint("polaris: accepted result")?;
                    if node.parent_id.is_some()
                        || self
                            .runner
                            .store
                            .complete_task_after_chat(self.task, user_seq)
                            .await?
                    {
                        return Ok(summary);
                    }
                    continue;
                }
                let outcome = outcome.unwrap();
                self.runner
                    .store
                    .put_decision(&Decision {
                        id: DecisionId::new(),
                        task_id: self.task,
                        agent_id: node.id,
                        applies_at: self.runner.store.last_event_seq(self.task).await?,
                        deviation: DeviationLevel::Moderate,
                        level: InterventionLevel::Correct,
                        rationale: outcome.reason.clone(),
                        instruction: None,
                        confidence: 1.0,
                    })
                    .await?;
                if self
                    .runner
                    .config
                    .max_revisions
                    .is_some_and(|max| revisions >= max)
                {
                    return Err(OrchestratorError::Incomplete(outcome.reason));
                }
                revisions += 1;
                rejected = Some(RejectedDelivery {
                    diff: evidence,
                    summary,
                    tool_output,
                    reason: outcome.reason.clone(),
                    user_seq,
                });
                executor.inject_intervention(outcome.reason);
            } else if let Some(evidence) = if pending.is_none()
                && (anomaly
                    || node_steps
                        .is_multiple_of(self.runner.config.supervisor_every_n_steps.max(1)))
            {
                let evidence = git.workspace_evidence(&baseline)?;
                if anomaly || has_explicit_acceptance {
                    Some(evidence.unwrap_or_default())
                } else {
                    evidence
                }
            } else {
                None
            } {
                let sha = git.checkpoint("polaris: review checkpoint")?;
                let checkpoint = executor.checkpoint();
                let stored_checkpoint = Checkpoint {
                    id: CheckpointId::new(),
                    task_id: self.task,
                    created_at: chrono::Utc::now(),
                    git_sha: sha.clone(),
                    event_seq: self.runner.store.last_event_seq(self.task).await?,
                    completed_goals: vec![],
                    note: Some(format!("node={} steps={node_steps}", node.id)),
                };
                self.runner.store.put_checkpoint(&stored_checkpoint).await?;
                self.emit(
                    node.id,
                    EventKind::CheckpointCreated {
                        checkpoint_id: stored_checkpoint.id,
                    },
                    None,
                )
                .await?;
                let events: Vec<_> = self
                    .runner
                    .store
                    .recent_events(self.task, 100)
                    .await?
                    .into_iter()
                    .filter(|e| {
                        e.agent_id == Some(node.id)
                            && !matches!(
                                e.kind,
                                EventKind::RoleActivity { .. } | EventKind::AgentChanged { .. }
                            )
                    })
                    .collect();
                let seq = self.runner.store.last_event_seq(self.task).await?;
                let snapshot = node.clone();
                let context = self.clone();
                self.reviews_active.fetch_add(1, Ordering::SeqCst);
                let lease = ReviewLease(self.reviews_active.clone());
                pending = Some(PendingReview {
                    future: ReviewTask(tokio::spawn(async move {
                        let _lease = lease;
                        context
                            .review(&snapshot, evidence, events, seq, user_seq)
                            .await
                    })),
                    sha,
                    checkpoint,
                });
            } else if node_steps.is_multiple_of(self.runner.config.checkpoint_every_n_steps.max(1))
            {
                git.checkpoint("polaris: execution checkpoint")?;
            }
        }
    }
    async fn delegate(
        self: &Arc<Self>,
        parent: &AgentNode,
        workspace: &std::path::Path,
        tasks: Vec<DelegatedTask>,
    ) -> Result<String> {
        let mut children = FuturesUnordered::new();
        for task in tasks {
            let id = AgentId::new();
            let branch = format!("polaris/{}/{}", self.task, id);
            let checkout = ChildWorkspace::create(workspace, branch.clone())?;
            let node = AgentNode {
                id,
                task_id: self.task,
                parent_id: Some(parent.id),
                role: task.role,
                title: task.title,
                instruction: task.instruction,
                dod: task.dod,
                status: AgentStatus::Pending,
                branch,
                result: String::new(),
            };
            self.save_node(&node).await?;
            self.runner
                .store
                .role_message(
                    self.task,
                    parent.id,
                    vec![id],
                    ChatKind::Handoff,
                    node.instruction.clone(),
                    None,
                )
                .await?;
            children.push(async move {
                let result = self.node(node.clone(), checkout.path()).await;
                (node, checkout, result)
            });
        }
        // Keep each checkout until all workers are quiescent, then integrate serially.
        let mut finished = Vec::new();
        while let Some(child) = self.wait(async { Ok(children.next().await) }).await? {
            finished.push(child);
        }
        let mut observations = Vec::new();
        let mut conflicted = false;
        for (node, checkout, result) in finished {
            let result = match result {
                Ok(summary) if !conflicted => {
                    format!("{}\n{}", summary, checkout.merge_into(workspace)?)
                }
                Ok(summary) => format!(
                    "{}\n待合并分支：{}；先解决现有冲突，再合并该分支。",
                    summary, node.branch
                ),
                Err(e @ (OrchestratorError::Cancelled | OrchestratorError::BudgetExhausted)) => {
                    return Err(e)
                }
                Err(e) => format!(
                    "子任务失败；未合并：{}；分支：{}",
                    crate::memory::scrub(&e.to_string()),
                    node.branch
                ),
            };
            observations.push(format!("{} [{}]: {}", node.title, node.id, result));
            conflicted = GitOps::new(workspace).has_conflicts()?;
        }
        Ok(observations.join("\n"))
    }
}
