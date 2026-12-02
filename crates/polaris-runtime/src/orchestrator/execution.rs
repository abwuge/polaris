//! Command-tree execution and delivery.
use std::collections::HashSet;

use super::*;

struct RejectedDelivery {
    fingerprint: Option<[u8; 32]>,
    hard_check_failed: bool,
    checks: Vec<String>,
    summary: String,
    tool_output: Vec<String>,
    reason: String,
    user_seq: u64,
}
impl RunContext {
    pub(super) fn node<'a>(
        self: &'a Arc<Self>,
        node: AgentNode,
        workspace: PathBuf,
    ) -> BoxFuture<'a, Result<String>> {
        self.node_with_executor(node, workspace, None)
    }

    pub(super) fn node_with_executor<'a>(
        self: &'a Arc<Self>,
        mut node: AgentNode,
        workspace: PathBuf,
        checkpoint: Option<Executor>,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            node.status = AgentStatus::Running;
            self.save_node(&node).await?;
            let result = self.node_inner(&mut node, workspace, checkpoint).await;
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
        checkpoint: Option<Executor>,
    ) -> Result<String> {
        let binding = self.node_binding(node).await?;
        let followup = self
            .root_followup
            .as_ref()
            .filter(|_| node.parent_id.is_none());
        let goal = followup.map_or(&node.instruction, |(original, _)| original);
        let retained = if followup.is_some() {
            self.runner.execution_sessions.take(self.task, &binding).await
                .filter(|executor| executor.workspace() == workspace)
        } else {
            None
        };
        let mut executor = if let Some(executor) = checkpoint {
            executor
        } else if let Some(mut executor) = retained {
            executor.resume(self.runner.config.context.clone());
            executor
        } else {
            let client = binding
                .client
                .execution_session()
                .unwrap_or_else(|| binding.client.clone());
            let mut executor = Executor::new(
                self.runner.scoped_client(self.task, node, client),
                binding.model.clone(),
                workspace.clone(),
                goal.clone(),
                node.dod.criteria.clone(),
            )
            .with_context(self.runner.config.context.clone(), binding.client.clone())
            .with_agent(node.id);
            if let Some((_, context)) = followup {
                executor = executor.with_followup(context.clone());
            }
            if node.role != AgentRole::Executor {
                executor = executor
                    .as_controller()
                    .with_delegation_models(self.delegation_models().await?);
            }
            executor.with_conversations()
        };
        let conversations = crate::conversations::ConversationAccess {
            store: &self.runner.store,
            current: self.task,
            dispatch: self.runner.chat_dispatch.as_deref(),
        };
        let mut telemetry = Telemetry::new(self.task, EventSeq::ZERO);
        let mut revisions = 0_u64;
        let mut dod = node.dod.clone();
        let mut repair_commands = HashSet::new();
        let mut ran_new_repair = false;
        let mut rejected: Option<RejectedDelivery> = None;
        let mut delegated = false;
        loop {
            self.check_budget().await?;
            self.process_chat().await?;
            let user_seq = self.runner.store.latest_user_message(self.task).await?;
            self.role_event(
                node,
                &binding.model,
                RoleStatus::Running,
                "执行下一步".into(),
                TokenUsage::default(),
            )
            .await?;
            let reflection = match &self.runner.memory {
                Some(memory) => {
                    if let Some(observations) = executor.reflection_observations() {
                        memory.prepare_live_reflection(self.task, node, observations).await
                            .unwrap_or_else(|error| {
                                tracing::warn!(%error, "could not prepare live reflection");
                                None
                            })
                    } else {
                        None
                    }
                }
                None => None,
            };
            let result = self
                .wait(async {
                    Ok(executor
                        .step_with_reflection(reflection.as_ref(), Some(&conversations))
                        .await)
                })
                .await?;
            let tokens = executor.take_usage();
            self.charge(tokens, 0).await?;
            let (line, changes) = match result {
                Ok(step) => step,
                Err(error) => {
                    let message = crate::memory::scrub(&error.to_string());
                    self.role_event(node, &binding.model, RoleStatus::Failed, message, tokens)
                        .await?;
                    // Only checkpoint failures before the next action, on a direct initial round.
                    if node.id == self.root && followup.is_none() && !delegated && rejected.is_none()
                        && matches!(error, crate::executor::ExecutorError::Llm(crate::llm::LlmError::Provider(_)))
                    {
                        if let Ok(Some(evidence)) = executor.workspace_evidence().await {
                            let boundary = FailureBoundary {
                                event_start: self.event_start,
                                chat_start: self.chat_start,
                                usage: *self.usage.lock().await,
                                workspace_fingerprint: evidence.fingerprint,
                            };
                            self.runner.execution_sessions.retain(self.task, binding, executor, Some(boundary)).await;
                        }
                    }
                    return Err(RoleError::new(error.to_string()).into());
                }
            };
            self.charge(TokenUsage::default(), 1).await?;
            self.role_event(
                node,
                &binding.model,
                RoleStatus::Completed,
                "执行步骤完成".into(),
                tokens,
            )
            .await?;
            if self.memory_enabled().await {
                if let Some((text, truncated)) = executor.latest_evidence() {
                    let evidence = self.runner.store
                        .memory_evidence_bounded(self.task, "tool_observation", &text, truncated)
                        .await?;
                    executor.set_latest_evidence_id(evidence.id);
                }
                if let (Some(memory), Some(checkpoint), Some(changes)) =
                    (&self.runner.memory, reflection, changes)
                {
                    if let Err(error) = memory.queue_live_reflection(self.task, checkpoint, changes).await {
                        tracing::warn!(%error, "could not queue live reflection");
                    }
                }
            }
            let mut completion = None;
            for event in telemetry.ingest_line(&line)?.events {
                if let EventKind::ExecutorExited { reason, .. } = &event.kind {
                    completion = Some(reason.clone());
                }
                if rejected
                    .as_ref()
                    .is_some_and(|previous| previous.hard_check_failed)
                {
                    if let EventKind::ToolCall(call) = &event.kind {
                        if let Some(command) = &call.command {
                            // A setup command may repair an ignored dependency without changing the diff.
                            if call.exit_code == Some(0) && !dod.checks.contains(command) {
                                ran_new_repair |= repair_commands.insert(command.clone());
                            }
                        }
                    }
                }
                self.emit(node.id, event.kind, event.executor_intent)
                    .await?;
            }
            if let Some((kind, text)) = executor
                .latest_chat()
                .filter(|_| node.id != self.root || completion.is_none())
            {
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
            if let Some((tasks, integration_checks)) = executor.delegation() {
                delegated = true;
                let tasks = tasks.to_vec();
                for check in integration_checks {
                    if !dod.checks.contains(check) {
                        dod.checks.push(check.clone());
                    }
                }
                executor.track_workspace().await?;
                node.status = AgentStatus::Waiting;
                self.save_node(node).await?;
                let result = if node.id == self.root {
                    self.delegate_with_chat(node, &workspace, tasks, &mut executor, user_seq)
                        .await?
                } else {
                    self.delegate(node, &workspace, tasks).await?
                };
                node.status = AgentStatus::Running;
                self.save_node(node).await?;
                executor.finish_delegation(result);
            }
            if let Some(summary) = completion {
                let evidence = executor.workspace_evidence().await?;
                let fingerprint = evidence.as_ref().map(|e| e.fingerprint);
                let needs_review =
                    evidence.is_some() || !dod.criteria.is_empty() || !dod.checks.is_empty();
                let tool_output = if needs_review {
                    self.runner
                        .store
                        .recent_tool_output(self.task, node.id, self.chat_start)
                        .await?
                } else {
                    Vec::new()
                };
                let outcome = if needs_review {
                    if self.runner.store.latest_user_message(self.task).await? != user_seq {
                        continue;
                    }
                    if let Some(previous) = &rejected {
                        let unchanged = if previous.hard_check_failed {
                            previous.checks == dod.checks && !ran_new_repair
                        } else {
                            previous.summary == summary
                                && previous.tool_output == tool_output
                                && previous.user_seq == user_seq
                        };
                        if previous.fingerprint == fingerprint && unchanged {
                            return Err(OrchestratorError::Incomplete(previous.reason.clone()));
                        }
                    }
                    let quality = self.quality_node().await?;
                    let binding = self.binding(quality.role).await?;
                    let qa = self.reviewer.get_or_init(|| async {
                        let client = binding.client.execution_session()
                            .unwrap_or_else(|| binding.client.clone());
                        let mut qa = QualityGate::new(
                            self.runner.scoped_client(self.task, &quality, client),
                            binding.model.clone(),
                        )
                        .with_chat(self.runner.store.clone(), quality.id);
                        if let Some(memory) = &self.runner.memory {
                            qa = qa.with_memory(memory.clone());
                        }
                        qa
                    }).await;
                    let mut execution_events: Vec<_> = self
                        .runner
                        .store
                        .events_after(self.task, self.event_start)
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
                    if execution_events.len() > 80 {
                        let start = execution_events.len() - 80;
                        execution_events.drain(..start);
                    }
                    let outcome = self
                        .call(
                            &quality,
                            &binding.model,
                            "运行验收命令并检查实际变更",
                            qa.evaluate(
                                self.task,
                                &workspace,
                                crate::qa::AcceptanceEvidence {
                                    subject: Some(node.id),
                                    goal: &node.instruction,
                                    dod: &dod,
                                    proposal: &summary,
                                    workspace_changes: evidence.as_ref().map(|e| e.paths.as_str()),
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
                    if node.parent_id.is_some()
                        || self
                            .runner
                            .store
                            .complete_task_after_chat(self.task, user_seq, node.id, &summary)
                            .await?
                    {
                        if node.id == self.root {
                            self.runner.execution_sessions.retain(self.task, binding, executor, None).await;
                        }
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
                    fingerprint,
                    hard_check_failed: !outcome.failed_checks.is_empty(),
                    checks: dod.checks.clone(),
                    summary,
                    tool_output,
                    reason: outcome.reason.clone(),
                    user_seq,
                });
                ran_new_repair = false;
                executor.inject_intervention(outcome.reason);
            }
        }
    }
    async fn delegate_with_chat(
        self: &Arc<Self>,
        parent: &AgentNode,
        workspace: &std::path::Path,
        tasks: Vec<DelegatedTask>,
        executor: &mut Executor,
        started_at_user_seq: u64,
    ) -> Result<String> {
        let mut ready = self.runner.store.chat_ready.subscribe();
        let delegation = self.delegate(parent, workspace, tasks);
        tokio::pin!(delegation);
        loop {
            let pending = async {
                loop {
                    if let Some(message) = self
                        .runner
                        .store
                        .pending_chat_after(self.task, parent.id, started_at_user_seq)
                        .await?
                    {
                        return Ok::<_, OrchestratorError>(message);
                    }
                    loop {
                        match ready.recv().await {
                            Ok(task) if task == self.task => break,
                            Err(broadcast::error::RecvError::Lagged(_)) => break,
                            Ok(_) => continue,
                            Err(broadcast::error::RecvError::Closed) => {
                                unreachable!("runner owns the sender")
                            }
                        }
                    }
                }
            };
            let message = tokio::select! {
                result = &mut delegation => return result,
                message = pending => message?,
            };
            let reply = self.reply_during_delegation(parent, executor, &message);
            tokio::pin!(reply);
            tokio::select! {
                result = &mut delegation => {
                    let result = result?;
                    reply.await?;
                    return Ok(result);
                }
                result = &mut reply => result?,
            }
        }
    }

    async fn reply_during_delegation(
        &self,
        parent: &AgentNode,
        executor: &mut Executor,
        message: &ChatMessage,
    ) -> Result<()> {
        let children: Vec<_> = self
            .runner
            .store
            .agents(self.task)
            .await?
            .into_iter()
            .filter(|node| node.parent_id == Some(parent.id))
            .collect();
        let decisions = self.runner.store.list_decisions(self.task).await?;
        let statuses: Vec<_> = children
            .iter()
            .map(|child| {
                let last_check = decisions
                    .iter()
                    .rev()
                    .find(|decision| {
                        decision.agent_id == child.id && decision.applies_at > self.event_start
                    })
                    .map(|decision| decision.rationale.chars().take(2000).collect::<String>());
                serde_json::json!({
                    "id": child.id,
                    "title": child.title,
                    "status": child.status,
                    "latest_rejection": last_check,
                    "result": child.result.chars().take(1000).collect::<String>(),
                })
            })
            .collect();
        let active: Vec<_> = children
            .into_iter()
            .filter(|node| {
                matches!(
                    node.status,
                    AgentStatus::Pending | AgentStatus::Running | AgentStatus::Waiting
                )
            })
            .collect();
        let context = serde_json::json!({
            "type": "reply_during_delegation",
            "user_message": { "id": message.id, "content": message.content },
            "children": statuses,
        });
        let model = executor.model().clone();
        self.call(
            parent,
            &model,
            "回复等待期间的用户消息",
            async {
                let result = executor.reply_during_delegation(context).await;
                crate::chat::finish_chat_response(
                    &self.runner.store,
                    message,
                    parent,
                    &active,
                    true,
                    result,
                )
                .await
            },
        )
        .await?;
        Ok(())
    }
    async fn delegate(
        self: &Arc<Self>,
        parent: &AgentNode,
        workspace: &std::path::Path,
        tasks: Vec<DelegatedTask>,
    ) -> Result<String> {
        let source = Snapshot::capture_async(workspace.to_owned()).await?;
        let mut children = FuturesUnordered::new();
        let mut observations = Vec::new();
        for task in tasks {
            let model_binding = match task.model {
                Some(model) => match self.delegated_binding(task.role, &model).await? {
                    Some(binding) => Some(binding),
                    None => {
                        observations.push(format!(
                            "{}：已连接的模型服务未列出 {model}，子任务未启动。",
                            task.title
                        ));
                        continue;
                    }
                },
                None => None,
            };
            let id = AgentId::new();
            let checkout =
                ChildWorkspace::create_async(workspace.to_owned(), source.clone()).await?;
            let node = AgentNode {
                id,
                task_id: self.task,
                parent_id: Some(parent.id),
                role: task.role,
                model_binding,
                title: task.title,
                instruction: task.instruction,
                dod: task.dod,
                status: AgentStatus::Pending,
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
                let result = self.node(node.clone(), checkout.path().to_owned()).await;
                (node, checkout, result)
            });
        }
        // Keep each checkout until all workers are quiescent, then integrate serially.
        let mut finished = Vec::new();
        while let Some(child) = children.next().await {
            finished.push(child);
        }
        for (mut node, mut checkout, result) in finished {
            let result = match result {
                Ok(summary) if !self.runner.cancel.load(Ordering::SeqCst) => {
                    match checkout.integrate_async(workspace.to_owned()).await {
                        Ok(()) => format!("{summary}\n子任务已合并"),
                        Err(error) => {
                            let recovery = checkout.recover_async().await;
                            format!("{summary}\n未合并：{error}\n{recovery}")
                        }
                    }
                }
                Ok(summary) => format!("{summary}\n{}", checkout.recover_async().await),
                Err(error) => format!(
                    "子任务未交付：{}\n{}",
                    crate::memory::scrub(&error.to_string()),
                    checkout.recover_async().await,
                ),
            };
            node.status = self.runner.store.agent(self.task, node.id).await?.status;
            node.result = result.trim().to_owned();
            self.save_node(&node).await?;
            observations.push(format!("{} [{}]: {}", node.title, node.id, node.result));
        }
        self.check_budget().await?;
        Ok(observations.join("\n"))
    }
}
