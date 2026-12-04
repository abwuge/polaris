//! Command-tree execution and delivery.
use std::collections::HashSet;
use sha2::Digest;

use super::*;

fn pending_effect(step: &crate::executor::ExecutorStep) -> Option<String> {
    use crate::executor::ExecutorStep;
    match step {
        ExecutorStep::GenerateImage { filename, intent, .. } => Some(format!("generate image {filename:?}; intent: {intent}")),
        ExecutorStep::Run { command, intent } => Some(format!("shell command {command:?}; intent: {intent}")),
        ExecutorStep::Edit { file, intent, .. } => Some(format!("edit {file:?}; intent: {intent}")),
        ExecutorStep::Delegate { tasks, intent, .. } => Some(format!("delegate {} tasks; intent: {intent}", tasks.len())),
        ExecutorStep::Conversation {
            action: crate::conversations::ConversationAction::Send { .. }
                | crate::conversations::ConversationAction::RecordTodo { .. },
            intent,
        } => Some(format!("conversation action; intent: {intent}")),
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct ReviewedCompletion {
    summary: String,
    revision: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct RejectedDelivery {
    summary: String,
    fingerprint: Option<[u8; 32]>,
    hard_check_failed: bool,
    checks: Vec<String>,
    tool_output: HashSet<String>,
    reason: String,
    user_seq: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct PendingEffect {
    description: String,
    step: Option<crate::executor::ExecutorStep>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct ReviewProgress {
    revisions: u64,
    // Explicit writes/delegations/external actions in this turn cannot be
    // closed as an informational reply, even if they leave no diff.
    #[serde(default)]
    action_taken: bool,
    dod: Verification,
    repair_commands: HashSet<String>,
    ran_new_repair: bool,
    rejected: Option<RejectedDelivery>,
    reviewed_text_revision: bool,
    proposal: Option<(String, u64)>,
    acceptance_checks: Vec<crate::qa::CheckResult>,
    checked_revision: Option<(Option<[u8; 32]>, u64, Vec<String>)>,
    unresolved_revision: Option<Vec<(String, i64)>>,
    outcome: Option<crate::qa::QaOutcome>,
}

impl ReviewProgress {
    fn clear_proposal(&mut self) {
        self.proposal = None;
        self.outcome = None;
    }
}

/// The durable control plane for each executor, including its current review
/// and in-flight side effects. The executor transcript is a separate projection
/// committed atomically with this state at every action boundary.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ExecutionControl {
    round: uuid::Uuid,
    assignment: String,
    pending_effects: Vec<PendingEffect>,
    review: ReviewProgress,
}

impl ExecutionControl {
    fn new(round: uuid::Uuid, node: &AgentNode) -> Self {
        Self { round, assignment: node.instruction.clone(), pending_effects: Vec::new(),
            review: ReviewProgress { dod: node.verification.clone().unwrap_or_default(), ..Default::default() } }
    }

    pub(super) fn interrupted_effects(&self) -> Option<String> {
        let (first, rest) = self.pending_effects.split_first()?;
        let mut description = first.description.clone();
        for effect in rest {
            description.push_str("\nWhile waiting for delegation: ");
            description.push_str(&effect.description);
        }
        Some(description)
    }
}

struct DelegationReservations<'a> {
    active: &'a std::sync::Mutex<HashSet<AgentId>>,
    ids: Vec<AgentId>,
}
impl DelegationReservations<'_> {
    fn reserve(&mut self, id: AgentId) -> bool {
        if !self.active.lock().unwrap().insert(id) {
            return false;
        }
        self.ids.push(id);
        true
    }
    fn release(&mut self, id: AgentId) {
        self.ids.retain(|other| *other != id);
        self.active.lock().unwrap().remove(&id);
    }
}
impl Drop for DelegationReservations<'_> {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap();
        for id in &self.ids {
            active.remove(id);
        }
    }
}
enum WaitingTrigger {
    User(ChatMessage),
    ChildFailed { id: AgentId, title: String, result: String },
    ChildQuiet(Vec<(AgentId, u64)>),
}

fn check_tail(text: &str) -> String {
    let mut start = text.len().saturating_sub(4000);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn delivery_fingerprint(workspace: Option<[u8; 32]>, artifacts: &[crate::artifacts::PreparedArtifact]) -> Option<[u8; 32]> {
    if artifacts.is_empty() { return workspace; }
    let mut digest = sha2::Sha256::new();
    if let Some(hash) = workspace { digest.update(hash); }
    for a in artifacts {
        digest.update(a.reference.sha256.as_bytes());
        digest.update(a.reference.name.as_bytes());
        digest.update(a.reference.mime.as_bytes());
    }
    Some(digest.finalize().into())
}

impl RunContext {
    pub(super) fn node<'a>(
        self: &'a Arc<Self>,
        mut node: AgentNode,
        workspace: PathBuf,
    ) -> BoxFuture<'a, Result<ReviewedCompletion>> {
        Box::pin(async move {
            let role = self.runner.active_roles.register(&node);
            let previous_node = if node.id == self.root {
                self.round.prior_root.clone().unwrap_or_else(|| node.clone())
            } else { node.clone() };
            node.status = AgentStatus::Running;
            self.save_node(&node).await?;
            let recovery_path = workspace.display().to_string();
            let result = self.node_inner(&mut node, workspace, &role.stop).await;
            let cancelled = {
                let mut roles = role.roles.0.lock().unwrap();
                roles.remove(&node.id);
                role.stop.is_cancelled()
            };
            let result = if cancelled { Err(OrchestratorError::Cancelled) } else { result };
            match &result {
                Ok(_) if node.id == self.root && self.replied_only.load(Ordering::SeqCst) => {
                    node = previous_node;
                }
                Ok(completion) => {
                    let summary = &completion.summary;
                    // A child has proposed a valid result, but has not yet
                    // delivered to the parent until its checkout merges.
                    if node.parent_id.is_some() {
                        node.status = AgentStatus::Waiting;
                        node.result = format!("{summary}\n待合并；工作副本：{recovery_path}");
                    } else {
                        node.status = AgentStatus::Succeeded;
                        node.result = summary.clone();
                    }
                }
                Err(OrchestratorError::PausedForUpdate) if node.id == self.root && self.previous_status.is_some() => {
                    node = previous_node;
                }
                Err(OrchestratorError::PausedForUpdate) if node.id == self.root => {
                    node.status = AgentStatus::Pending;
                }
                Err(OrchestratorError::PausedForUpdate) => {
                    node.status = AgentStatus::Cancelled;
                }
                Err(OrchestratorError::Cancelled | OrchestratorError::BudgetExhausted) => {
                    node.status = AgentStatus::Cancelled
                }
                Err(e) => {
                    node.status = AgentStatus::Failed;
                    node.result = crate::util::scrub(&e.to_string());
                    if node.parent_id.is_some() {
                        node.result.push_str(&format!("\n工作副本：{recovery_path}"));
                    }
                }
            }
            self.save_node(&node).await?;
            result
        })
    }
    async fn request_revision(&self, node: &AgentNode) -> Result<u64> {
        if node.id == self.root {
            Ok(self.runner.store.latest_user_message(self.task).await?
                .max(self.runner.store.latest_role_request(self.task, node.id).await?))
        } else {
            Ok(self.runner.store.latest_role_request(self.task, node.id).await?)
        }
    }

    async fn node_inner(
        self: &Arc<Self>,
        node: &mut AgentNode,
        workspace: PathBuf,
        stop: &CancellationToken,
    ) -> Result<ReviewedCompletion> {
        let binding = self.wait(Some(stop), self.node_binding(node)).await?;
        let is_root = node.id == self.root;
        let followup = self
            .root_followup
            .as_ref()
            .filter(|_| node.parent_id.is_none());
        let goal = followup.map_or(&node.instruction, |(original, _)| original);
        let saved = self.runner.store.context_state::<crate::executor::ExecutorState>(
            self.task, node.id, "executor").await?;
        let stored_control = self.runner.store.context_state::<ExecutionControl>(
            self.task, node.id, "execution").await?;
        let artifact_staging = self.runner.store.artifact_staging(self.task, self.round.id);
        let interrupted = stored_control.as_ref().and_then(ExecutionControl::interrupted_effects);
        let same_assignment = stored_control.as_ref().is_some_and(|control|
            control.round == self.round.id && (is_root || control.assignment == node.instruction));
        let mut control = if same_assignment {
            stored_control.expect("existing assignment")
        } else {
            let mut control = ExecutionControl::new(self.round.id, node);
            if is_root && self.previous_status == Some(TaskStatus::Succeeded) {
                control.review.dod = Verification::default();
            }
            control
        };
        // The transport can be discarded at any time. All prompt state is
        // obtained from the role's durable transcript and control projection.
        let client = binding.client.execution_session().unwrap_or_else(|| binding.client.clone());
        let mut executor = Executor::new(
            self.runner.scoped_client(self.task, node, client),
            binding.model.clone(), workspace.clone(), goal.clone(),
            node.verification.as_ref().map(|v| v.criteria.clone()).unwrap_or_default(),
        )
        .with_context(self.runner.config.context.clone(),
            crate::llm::retry::scoped(binding.client.clone(), self.task, node.id))
        .with_agent(node.id)
        .with_durable_context(self.runner.store.clone(), self.task, node.id);
        if node.role != AgentRole::Executor { executor = executor.as_controller(); }
        executor = executor.with_conversations();
        let request_title = is_root && !self.review_saved_work;
        let has_saved = saved.is_some();
        if let Some(saved) = saved {
            executor.restore_state(saved);
            if !same_assignment {
                executor.start_assignment();
                if is_root && self.previous_status == Some(TaskStatus::Succeeded) {
                    executor.retire_completed_observations().await.map_err(|error| RoleError::new(error.to_string()))?;
                }
            }
            if let Some((_, context)) = followup {
                executor.continue_from_state(context.clone());
            } else if !is_root && !same_assignment {
                executor.continue_from_state(format!("Current assignment (continue the same role, not a new role): {}\nCurrent verification: {}",
                    node.instruction, serde_json::to_string(&node.verification).unwrap_or_default()));
            }
        } else {
            if let Some((_, context)) = followup {
                executor = executor.with_followup(context.clone());
            }

        }
        if is_root {
            executor.configure_visual_tool(binding.client.clone(), artifact_staging.clone(), !same_assignment);
        }
        if is_root && !same_assignment {
            executor.append_context(format!("For a requested file or visual deliverable, create the actual files in this turn's private output directory (create it when needed): {}. Use deliver with the files; never send local filesystem links. Existing files in the workspace can also be delivered. PNG, JPEG and WebP render inline; other formats are downloadable.", artifact_staging.display()));
        }
        if let Some(interrupted) = interrupted {
            let children = self.runner.store.agents(self.task).await?.into_iter()
                .filter(|child| child.parent_id == Some(node.id)).collect::<Vec<_>>();
            executor.append_context(format!(
                "Interrupted action (historical data): {interrupted}. No completed result was saved. Verify the actual outcome; do not replay a potentially completed action. Existing direct children: {}. Continue unfinished child work with resume_agent and the original role ID, rather than creating duplicate children.",
                serde_json::to_string(&children).unwrap_or_default()));
            // An interrupted check has an unknown outcome. It is not safe to
            // execute it again automatically. The model must reconcile it first.
            control.review.clear_proposal();
            control.review.acceptance_checks.clear();
            control.review.checked_revision = None;
            control.pending_effects.clear();
        }
        tracing::info!(task_id=%self.task, agent_id=%node.id, has_saved, same_assignment,
            "opened durable role execution context");
        let mut title = if node.id == self.root {
            self.runner.store.task_title(self.task).await.unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read task title");
                None
            })
        } else {
            None
        };
        if request_title && (followup.is_some() || title.is_none()) {
            executor.request_task_title(followup.is_some(), title.as_deref());
        }
        let conversations = crate::conversations::ConversationAccess {
            store: &self.runner.store,
            current: self.task,
            dispatch: self.runner.chat_dispatch.as_deref(),
        };
        let mut telemetry = Telemetry::new(self.task, EventSeq::ZERO);
        self.commit_execution(node.id, &executor, &control).await?;
        let review_saved_work = is_root && self.review_saved_work;
        let mut project_peers = is_root.then(crate::project_peers::ProjectPeers::default);
        let result = async {
            loop {
                self.check_budget().await?;
                self.check_request_admission()?;
                if node.id == self.root {
                    self.process_chat().await?;
                }
                let (completion, user_seq) = if let Some((summary, user_seq)) = control.review.proposal.clone() {
                    (Some(summary), user_seq)
                } else {
                    let user_seq = self.request_revision(node).await?;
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
                            if let Some(observations) = executor.take_evidence_observations(crate::memory::LIVE_REFLECTION_OBSERVATIONS) {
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
                    self.check_request_admission()?;
                    let decision = self.wait(Some(stop), async {
                        if let Some(peers) = &mut project_peers {
                            match peers.snapshot(&self.runner.store, self.task).await {
                                Ok(snapshot) => executor.update_project_peers(snapshot),
                                Err(error) => tracing::warn!(%error, "could not read project peers"),
                            }
                            self.check_request_admission()?;
                        }
                        Ok(executor.decide_step(reflection.as_ref().map(|r| r as &dyn crate::executor::StepExtension)).await)
                    }).await;
                    let result = match decision {
                        Ok(Ok((step, changes))) => {
                            if stop.is_cancelled() || self.runner.cancel.load(Ordering::SeqCst) {
                                self.charge(executor.take_usage(), 0).await?;
                                return Err(OrchestratorError::Cancelled);
                            }
                            // Even a shell command that looks read-only can change
                            // ignored dependencies or external state. Invalidate
                            // cached check results on every potentially mutating action.
                            if matches!(step, crate::executor::ExecutorStep::Run { .. }
                                | crate::executor::ExecutorStep::Edit { .. }
                                | crate::executor::ExecutorStep::Delegate { .. }
                                | crate::executor::ExecutorStep::Conversation { .. })
                            {
                                control.review.acceptance_checks.clear();
                                control.review.checked_revision = None;
                                control.review.outcome = None;
                            }
                            if matches!(&step, crate::executor::ExecutorStep::Edit { .. }
                                | crate::executor::ExecutorStep::Delegate { .. }
                                | crate::executor::ExecutorStep::Conversation {
                                    action: crate::conversations::ConversationAction::Send { .. }
                                        | crate::conversations::ConversationAction::RecordTodo { .. }, ..
                                })
                            {
                                control.review.action_taken = true;
                            }
                            if let Some(effect) = pending_effect(&step) {
                                let description = self.runner.store.redact(&effect).await;
                                control.pending_effects.push(PendingEffect { description, step: Some(step.clone()) });
                                self.commit_execution(node.id, &executor, &control).await?;
                            }
                            let interruptible = matches!(step, crate::executor::ExecutorStep::Run { .. } | crate::executor::ExecutorStep::GenerateImage { .. });
                            if matches!(step, crate::executor::ExecutorStep::ListModels { .. }) {
                                executor.set_delegation_models(self.wait(Some(stop), self.delegation_models()).await?);
                            }
                            let action = executor.execute_step(step, changes, Some(&conversations));
                            if interruptible {
                                match self.wait(Some(stop), async { Ok(action.await) }).await {
                                    Ok(result) => result,
                                    Err(error) => {
                                        self.charge(executor.take_usage(), 0).await?;
                                        return Err(error);
                                    }
                                }
                            } else {
                                action.await
                            }
                        }
                        Ok(Err(error)) => Err(error),
                        Err(error) => {
                            self.charge(executor.take_usage(), 0).await?;
                            return Err(error);
                        }
                    };
                    let tokens = executor.take_usage();
                    self.charge(tokens, 0).await?;
                    let (line, changes) = match result {
                        Ok(step) => step,
                        Err(error) => {
                            let message = crate::util::scrub(&error.to_string());
                            self.role_event(node, &binding.model, RoleStatus::Failed, message, tokens)
                                .await?;
                            return Err(RoleError::new(error.to_string()).into());
                        }
                    };
                    if executor.delegation().is_none() {
                        control.pending_effects.clear();
                    }
                    if let Some(summary) = executor.terminal_summary() {
                        control.review.proposal = Some((summary, user_seq));
                        control.review.outcome = None;
                    }
                    self.commit_execution(node.id, &executor, &control).await?;
                    if let Some(candidate) = executor.take_task_title() {
                        if title.as_ref() != Some(&candidate) {
                            match self.emit(node.id, EventKind::TaskTitleChanged { title: candidate.clone() }, None).await {
                                Ok(_) => title = Some(candidate),
                                Err(error) => tracing::warn!(%error, "could not save task title"),
                            }
                        }
                    }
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
                        if control.review.rejected
                            .as_ref()
                            .is_some_and(|previous| previous.hard_check_failed)
                        {
                            if let EventKind::ToolCall(call) = &event.kind {
                                if let Some(command) = &call.command {
                                    // A setup command may repair an ignored dependency without changing the diff.
                                    if call.exit_code == Some(0) && !control.review.dod.checks.contains(command) {
                                        control.review.ran_new_repair |= control.review.repair_commands.insert(command.clone());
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
                        let tasks = tasks.to_vec();
                        for check in integration_checks {
                            if !control.review.dod.checks.contains(check) {
                                control.review.dod.checks.push(check.clone());
                            }
                        }
                        executor.track_workspace().await?;
                        node.status = AgentStatus::Waiting;
                        self.save_node(node).await?;
                        let step = executor.begin_delegation();
                        self.commit_execution(node.id, &executor, &control).await?;
                        let result = self.delegate_with_chat(
                            node, &workspace, tasks, &mut executor, user_seq, &mut control,
                        ).await?;
                        node.status = AgentStatus::Running;
                        self.save_node(node).await?;
                        executor.finish_delegation(step, result);
                    }
                    control.pending_effects.clear();
                    self.commit_execution(node.id, &executor, &control).await?;
                    (completion, user_seq)
                };
                if let Some(summary) = completion {
                    if executor.last_step_blocked() {
                        return Err(OrchestratorError::Blocked(summary));
                    }
                    let is_reply = executor.last_step_is_reply();
                    let answer_status = if is_reply && is_root { self.previous_status } else { None };
                    // A root informational answer is a first-class delivery, not
                    // an engineering submission. A failed task's status remains
                    // unchanged when the user merely asks about it.
                    if is_reply && (!is_root
                        || (answer_status.is_none() && (control.review.action_taken || review_saved_work
                            || !control.review.dod.criteria.is_empty()
                            || !control.review.dod.checks.is_empty()))) {
                        executor.inject_intervention("A reply is only for an informational root request. Complete the actual action and use done; do not bypass acceptance or mark unfinished work complete.".into());
                        control.review.clear_proposal();
                        self.commit_execution(node.id, &executor, &control).await?;
                        continue;
                    }
                    if is_root && answer_status.is_none() {
                        self.process_chat().await?;
                        let unfinished = self.runner.store.interrupted_members(self.task, node.id, self.chat_start).await?;
                        if !unfinished.is_empty() {
                            let reason = format!("仍有未完成的成员请求（角色 ID、消息序号）：{}。继续原角色处理这些请求，核验实际执行和合并；不得代答或把未完成请求标为成功。",
                                serde_json::to_string(&unfinished).unwrap_or_default());
                            if control.review.unresolved_revision.as_ref() == Some(&unfinished) {
                                control.review.clear_proposal();
                                executor.inject_intervention(reason.clone());
                                self.commit_execution(node.id, &executor, &control).await?;
                                return Err(OrchestratorError::Blocked(reason));
                            }
                            control.review.unresolved_revision = Some(unfinished);
                            executor.inject_intervention(reason);
                            control.review.clear_proposal();
                            self.commit_execution(node.id, &executor, &control).await?;
                            continue;
                        }
                        control.review.unresolved_revision = None;
                    }
                    control.review.proposal = Some((summary.clone(), user_seq));
                    let review_verification = if answer_status.is_some() { Verification::default() } else { control.review.dod.clone() };
                    // Keep a baseline even for an initially read-only child
                    // with local checks, so concurrent source edits invalidate
                    // a retained successful result.
                    if !control.review.dod.checks.is_empty() {
                        executor.track_workspace().await?;
                    }
                    let mut evidence = executor.workspace_evidence().await?;
                    let mut fingerprint = evidence.as_ref().map(|e| e.fingerprint);
                    let artifacts = if let Some(files) = executor.delivery_files() {
                        if !is_root {
                            executor.inject_intervention("Only the root assistant can deliver files to the user. Return their paths to your parent using done.".into());
                            control.review.clear_proposal();
                            self.commit_execution(node.id, &executor, &control).await?;
                            continue;
                        }
                        match crate::artifacts::prepare_artifacts(workspace.clone(), artifact_staging.clone(), files.to_vec()).await {
                            Ok(artifacts) => artifacts,
                            Err(error) => {
                                executor.inject_intervention(format!("File delivery failed validation: {error}. Correct the files or paths and use deliver again. No attachment was delivered."));
                                control.review.clear_proposal();
                                self.commit_execution(node.id, &executor, &control).await?;
                                continue;
                            }
                        }
                    } else { Vec::new() };
                    let artifact_only = !artifacts.is_empty() && !control.review.action_taken
                        && !review_saved_work && review_verification.criteria.is_empty()
                        && review_verification.checks.is_empty() && evidence.is_none();
                    // Only the explicitly informational reply action bypasses
                    // independent review. A done proposal still requires review,
                    // including claims of external effects or an empty diff.
                    let changed_workspace = evidence.as_ref().is_some_and(|changes| !changes.paths.is_empty());
                    if is_reply && answer_status.is_none() && changed_workspace {
                        executor.inject_intervention("This turn changed the workspace. Use done for the action and its verification, not an informational reply.".into());
                        control.review.clear_proposal();
                        self.commit_execution(node.id, &executor, &control).await?;
                        continue;
                    }
                    let mut tool_output = self.runner.store
                        .recent_tool_output(self.task, node.id, if review_saved_work { 0 } else { self.chat_start })
                        .await?;
                    if !artifacts.is_empty() {
                        let validated: Vec<_> = artifacts.iter().map(|a| serde_json::json!({
                            "name":a.reference.name,"mime":a.reference.mime,"size_bytes":a.reference.size_bytes,"sha256":a.reference.sha256
                        })).collect();
                        tool_output.push(format!("Runtime-validated attachment bytes for this delivery: {}", serde_json::to_string(&validated).unwrap_or_default()));
                        fingerprint = delivery_fingerprint(fingerprint, &artifacts);
                    }
                    let direct_reply = is_reply && !control.review.action_taken && !changed_workspace;
                    let outcome = if direct_reply || artifact_only { None } else {
                        if self.request_revision(node).await? != user_seq {
                            control.review.clear_proposal();
                            self.commit_execution(node.id, &executor, &control).await?;
                            continue;
                        }
                        let mut text_revision = false;
                        if let Some(previous) = control.review.rejected.clone().filter(|_| control.review.outcome.is_none()) {
                            let unchanged = previous.checks == control.review.dod.checks
                                && previous.user_seq == user_seq
                                && if previous.hard_check_failed {
                                    !control.review.ran_new_repair
                                } else {
                                    tool_output.iter().all(|output| previous.tool_output.contains(output))
                                };
                            if previous.fingerprint == fingerprint && unchanged {
                                // A changed answer can fix a semantic rejection without new
                                // evidence. Let QA judge once; wording cannot repair a hard check.
                                if previous.hard_check_failed
                                    || control.review.reviewed_text_revision
                                    || previous.summary.trim() == summary.trim()
                                {
                                    control.review.clear_proposal();
                                    executor.inject_intervention(previous.reason.clone());
                                    self.commit_execution(node.id, &executor, &control).await?;
                                    return Err(OrchestratorError::Incomplete(previous.reason));
                                }
                                text_revision = true;
                            } else {
                                control.review.reviewed_text_revision = false;
                            }
                        }
                        let revision = (fingerprint, user_seq, review_verification.checks.clone());
                        if control.review.checked_revision.as_ref() != Some(&revision) {
                            control.review.acceptance_checks.clear();
                            control.review.outcome = None;
                        }
                        control.review.checked_revision = Some(revision);
                        self.commit_execution(node.id, &executor, &control).await?;
                        if let Some(outcome) = control.review.outcome.clone() {
                            Some(outcome)
                        } else {
                        self.check_request_admission()?;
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
                        // Execute only the missing checks and commit each result.
                        // An uncertain check is never silently repeated.
                        {
                            for cmd in review_verification.checks.iter().skip(control.review.acceptance_checks.len()) {
                                self.check_request_admission()?;
                                let description = self.runner.store.redact(&format!("acceptance check {cmd:?}")).await;
                                control.pending_effects.push(PendingEffect { description, step: None });
                                self.commit_execution(node.id, &executor, &control).await?;
                                let out = self.wait(Some(stop), async {
                                    crate::command::run(&workspace, cmd).await
                                        .map_err(|error| RoleError::new(error.to_string()).into())
                                }).await?;
                                let result = crate::qa::CheckResult {
                                    command: cmd.clone(), exit_code: out.exit_code,
                                    stdout: check_tail(&out.stdout), stderr: check_tail(&out.stderr),
                                    truncated: out.stdout.len() > 4000 || out.stderr.len() > 4000,
                                };
                                control.review.acceptance_checks.push(result.clone());
                                control.pending_effects.pop();
                                // A check may itself generate files. Record the
                                // post-check workspace revision, not the old one.
                                evidence = executor.workspace_evidence().await?;
                                fingerprint = delivery_fingerprint(evidence.as_ref().map(|e| e.fingerprint), &artifacts);
                                control.review.checked_revision = Some((fingerprint, user_seq, review_verification.checks.clone()));
                                self.commit_execution(node.id, &executor, &control).await?;
                                if self.memory_enabled().await {
                                    let _ = self.runner.store.memory_evidence_bounded(self.task, "acceptance_result",
                                        &serde_json::to_string(&result).expect("check result is serializable"), result.truncated).await;
                                }
                                self.runner.store.role_message(self.task, quality.id, vec![node.id],
                                    ChatKind::Tool, format!("$ {cmd}\n退出码：{}\n\n{}\n{}",
                                        result.exit_code, result.stdout, result.stderr), None).await?;
                            }
                        }
                        let current_turn = is_root && (self.previous_status == Some(TaskStatus::Succeeded) || answer_status.is_some());
                        let guidance = self.runner.store.review_guidance(
                            self.task, node.id, user_seq,
                            if current_turn { self.chat_start } else { 0 },
                        ).await?;
                        // Review the current request, not an already accepted goal.
                        // Private addressed guidance stays inside the addressed role.
                        let assignment = if is_root {
                            self.root_followup.as_ref().map_or(self.goal.text.as_str(), |(original, _)| original.as_str())
                        } else { node.instruction.as_str() };
                        let review_goal = if current_turn {
                            format!("Review only the current public addressed requests below. Earlier accepted work is context, not a new acceptance criterion. Do not require it to be repeated.\nCurrent requests: {}", serde_json::to_string(&guidance).unwrap_or_default())
                        } else {
                            format!("Review actual completion of the assignment, including the current public addressed requests.\nAssigned goal: {assignment}\nPublic addressed guidance: {}", serde_json::to_string(&guidance).unwrap_or_default())
                        };
                        let outcome = self
                            .call(
                                &quality,
                                &binding.model,
                                "运行验收命令并检查实际变更",
                                Some(stop),
                                qa.evaluate_with_checks(
                                    self.task,
                                    &workspace,
                                    crate::qa::AcceptanceEvidence {
                                        subject: Some(node.id),
                                        goal: &review_goal,
                                        dod: &review_verification,
                                        proposal: &summary,
                                        workspace_changes: evidence.as_ref().map(|e| e.paths.as_str()),
                                        tool_output: &tool_output,
                                        events: &execution_events,
                                    },
                                    &mut control.review.acceptance_checks,
                                ),
                            )
                            .await?;
                        control.review.reviewed_text_revision |= text_revision;
                        control.review.outcome = Some(outcome.clone());
                        self.commit_execution(node.id, &executor, &control).await?;
                        Some(outcome)
                        }
                    };
                    if self.request_revision(node).await? != user_seq {
                        control.review.clear_proposal();
                        self.commit_execution(node.id, &executor, &control).await?;
                        continue;
                    }
                    if node.parent_id.is_none() {
                        *self.last_qa.lock().await = outcome.clone();
                    }
                    if outcome.as_ref().is_none_or(|outcome| outcome.passed) {
                        control.review.proposal = Some((summary.clone(), user_seq));
                        if node.id == self.root {
                            self.process_chat().await?;
                        }
                        if stop.is_cancelled() || self.runner.cancel.load(Ordering::SeqCst) {
                            return Err(OrchestratorError::Cancelled);
                        }
                        if self.request_revision(node).await? != user_seq {
                            control.review.clear_proposal();
                            self.commit_execution(node.id, &executor, &control).await?;
                            continue;
                        }
                        if node.parent_id.is_some()
                            || self.runner.store.finish_reviewed_chat(
                                self.task, user_seq, node.id, &summary, answer_status, self.chat_start, &artifacts,
                            ).await?
                        {
                            if answer_status.is_some() {
                                self.replied_only.store(true, Ordering::SeqCst);
                            }
                            return Ok(ReviewedCompletion { summary, revision: user_seq });
                        }
                        control.review.clear_proposal();
                        self.commit_execution(node.id, &executor, &control).await?;
                        continue;
                    }
                    let outcome = outcome.unwrap();
                    let exhausted = self.runner.config.max_revisions
                        .is_some_and(|max| control.review.revisions >= max);
                    if !exhausted { control.review.revisions += 1; }
                    let correction = format!("Review found a material defect: {}\nPreserve every correct, relevant part of the previous proposed delivery. Make the smallest necessary correction, and return the complete revised delivery, not merely the correction. Previous proposed delivery (data): {}", outcome.reason, serde_json::to_string(&summary).unwrap_or_default());
                    control.review.rejected = Some(RejectedDelivery {
                        summary,
                        fingerprint,
                        hard_check_failed: !outcome.failed_checks.is_empty(),
                        checks: control.review.dod.checks.clone(),
                        tool_output: tool_output.into_iter().collect(),
                        reason: outcome.reason.clone(),
                        user_seq,
                    });
                    control.review.ran_new_repair = false;
                    if !outcome.failed_checks.is_empty() {
                        control.review.acceptance_checks.clear();
                        control.review.checked_revision = None;
                    }
                    control.review.clear_proposal();
                    executor.inject_intervention(correction);
                    self.commit_execution(node.id, &executor, &control).await?;
                    self.runner.store.put_decision(&Decision {
                        id: DecisionId::new(), task_id: self.task, agent_id: node.id,
                        applies_at: self.runner.store.last_event_seq(self.task).await?,
                        deviation: DeviationLevel::Moderate, level: InterventionLevel::Correct,
                        rationale: outcome.reason.clone(), instruction: None, confidence: 1.0,
                    }).await?;
                    if exhausted {
                        return Err(OrchestratorError::Incomplete(outcome.reason));
                    }
                }
            }
        }.await;
        result
    }
    async fn delegate_with_chat(
        self: &Arc<Self>,
        parent: &AgentNode,
        workspace: &std::path::Path,
        tasks: Vec<DelegatedTask>,
        executor: &mut Executor,
        started_at_user_seq: u64,
        control: &mut ExecutionControl,
    ) -> Result<String> {
        let mut ready = self.runner.store.chat_ready.subscribe();
        let (notice_tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
        let delegation = self.delegate(parent, workspace, tasks, Some(notice_tx));
        tokio::pin!(delegation);
        let mut handled_through = started_at_user_seq;
        let mut watchdog = tokio::time::interval(Duration::from_secs(15));
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.runner.updating.load(Ordering::SeqCst) {
                return delegation.await;
            }
            let pending = async {
                loop {
                    if let Some(message) = self
                        .runner
                        .store
                        .pending_chat_after(self.task, parent.id, handled_through)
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
            let trigger = tokio::select! {
                biased;
                result = &mut delegation => return result,
                message = pending => WaitingTrigger::User(message?),
                Some(notice) = notices.recv() => notice,
                _ = watchdog.tick() => {
                    let quiet = self.runner.active_roles.stalled_children(
                        parent.id, tokio::time::Instant::now(), Duration::from_secs(90));
                    if quiet.is_empty() { continue; }
                    WaitingTrigger::ChildQuiet(quiet)
                }
            };
            if let WaitingTrigger::User(message) = &trigger {
                handled_through = handled_through.max(message.seq);
            }
            let reply = self.work_during_delegation(parent, executor, &trigger, control);
            tokio::pin!(reply);
            tokio::select! {
                result = &mut delegation => {
                    let result = result?;
                    match reply.await {
                        Ok(()) | Err(OrchestratorError::PausedForUpdate) => return Ok(result),
                        Err(error) => return Err(error),
                    }
                }
                result = &mut reply => match result {
                    Ok(()) => {}
                    Err(OrchestratorError::PausedForUpdate) => return delegation.await,
                    Err(error) => return Err(error),
                },
            }
        }
    }

    async fn work_during_delegation(
        self: &Arc<Self>,
        parent: &AgentNode,
        executor: &mut Executor,
        trigger: &WaitingTrigger,
        control: &mut ExecutionControl,
    ) -> Result<()> {
        let depth = control.pending_effects.len();
        match self.work_during_delegation_inner(parent, executor, trigger, control).await {
            Err(OrchestratorError::Role(error)) => {
                let reason = crate::util::scrub(&error.to_string());
                self.role_event(parent, executor.model(), RoleStatus::Failed,
                    reason.clone(), TokenUsage::default()).await?;
                if let WaitingTrigger::User(message) = trigger {
                    self.runner.store.finish_delivery(message.id, parent.id, Some(&reason)).await?;
                }
                executor.begin_waiting_request(serde_json::json!({
                    "type":"waiting_request_failed","reason":reason,
                    "uncertain_actions":control.interrupted_effects(),
                    "instruction":"Continue the delegated work; verify any partial actions before repeating them."
                }));
                control.pending_effects.truncate(depth);
                self.commit_execution(parent.id, executor, control).await?;
                Ok(())
            }
            other => other,
        }
    }

    async fn work_during_delegation_inner(
        self: &Arc<Self>,
        parent: &AgentNode,
        executor: &mut Executor,
        trigger: &WaitingTrigger,
        control: &mut ExecutionControl,
    ) -> Result<()> {
        use crate::executor::{ExecutorStep, WaitingAction};
        let stop = self.runner.active_roles.token(parent.id).expect("waiting parent is active");
        let model = executor.model().clone();
        let nodes = self.runner.store.agents(self.task).await?;
        let children: Vec<_> = nodes.iter().filter(|node| node.parent_id == Some(parent.id)).collect();
        let decisions = self.runner.store.list_decisions(self.task).await?;
        let statuses: Vec<_> = children.iter().map(|child| {
            let last_check = decisions.iter().rev()
                .find(|decision| decision.agent_id == child.id && decision.applies_at > self.event_start)
                .map(|decision| decision.rationale.chars().take(2000).collect::<String>());
            serde_json::json!({
                "id": child.id, "title": child.title, "status": child.status,
                "latest_rejection": last_check,
                "result": child.result.chars().take(1000).collect::<String>(),
            })
        }).collect();
        let (context, label) = match trigger {
            WaitingTrigger::User(message) => (serde_json::json!({
                "type": "reply_during_delegation",
                "user_message": { "id": message.id, "content": message.content },
                "children": statuses,
                "instruction": "Handle this addressed request using ordinary actions, then send a linked reply. Do not end the parent task while children are running."
            }), "委派期间处理用户请求"),
            WaitingTrigger::ChildFailed { id, title, result } => (serde_json::json!({
                "type": "supervise_during_delegation",
                "failed_child": {"id":id,"title":title,"result":result},
                "children": statuses,
                "instruction": "A direct child failed while siblings are still working. Inspect evidence, repair or reassign only if useful, and preserve independent work. Reply with the supervision decision when done. This event is not a new user request."
            }), "委派期间处理子任务失败"),
            WaitingTrigger::ChildQuiet(quiet) => (serde_json::json!({
                "type":"supervise_during_delegation",
                "quiet_children":quiet.iter().map(|(id, seconds)| serde_json::json!({"id":id,"quiet_seconds":seconds})).collect::<Vec<_>>(),
                "children":statuses,
                "instruction":"These direct children have emitted no execution activity for at least 90 seconds. This is a warning, not proof of failure. Consider whether a useful action, handoff or stop is warranted; otherwise reply briefly and let work continue. No repeated model polling."
            }), "委派期间检查静默子任务"),
        };
        executor.begin_waiting_request(context);
        let conversations = crate::conversations::ConversationAccess {
            store: &self.runner.store, current: self.task,
            dispatch: self.runner.chat_dispatch.as_deref(),
        };
        loop {
            self.check_budget().await?;
            self.check_request_admission()?;
            self.role_event(parent, &model, RoleStatus::Running, label.into(), TokenUsage::default()).await?;
            let decision = self.wait(Some(&stop), async {
                executor.decide_during_delegation().await.map_err(OrchestratorError::Role)
            }).await;
            let usage = match &decision {
                Ok((_, usage)) => *usage,
                Err(OrchestratorError::Role(error)) => error.usage,
                _ => TokenUsage::default(),
            };
            self.charge(usage, 1).await?;
            let (action, _) = decision?;
            self.role_event(parent, &model, RoleStatus::Completed, "委派期间执行步骤".into(), usage).await?;
            let reply = match action {
                WaitingAction::Reply(reply) => Some(reply),
                WaitingAction::Step(ExecutorStep::Done { summary } | ExecutorStep::Reply { summary }) => {
                    Some(crate::chat::ChatReply::text(summary))
                }
                WaitingAction::Step(ExecutorStep::Deliver { .. }) => {
                    executor.begin_waiting_request(serde_json::json!({
                        "instruction":"Do not close the parent or claim file delivery while delegation is active. Finish the current addressed request with a linked reply; deliver files at the final root boundary."
                    }));
                    None
                }
                WaitingAction::Step(ExecutorStep::Blocked { reason }) => {
                    // The other children still own work: explain the blocker
                    // without terminating their independent execution.
                    Some(crate::chat::ChatReply::text(reason))
                }
                WaitingAction::Step(step) => {
                    self.execute_waiting_step(parent, executor, step, control, &conversations, &stop).await?;
                    None
                }
            };
            if let Some(reply) = reply {
                let active: Vec<_> = self.runner.store.agents(self.task).await?
                    .into_iter().filter(|node| node.parent_id == Some(parent.id) || Some(node.id) == parent.parent_id)
                    .collect();
                match trigger {
                    WaitingTrigger::User(message) => {
                        crate::chat::acknowledge_execution_request(
                            &self.runner.store, message, parent, &active, reply,
                            |id| self.runner.active_roles.stop(id, Some(parent.id)),
                        ).await?;
                    }
                    WaitingTrigger::ChildFailed { .. } | WaitingTrigger::ChildQuiet(_) => {
                        crate::chat::publish_supervision_reply(
                            &self.runner.store, parent, &active, reply,
                            |id| self.runner.active_roles.stop(id, Some(parent.id)),
                        ).await?;
                    }
                }
                executor.begin_waiting_request(serde_json::json!({
                    "type":"waiting_request_handled",
                    "instruction":"This addressed request or supervision event is handled. Resume the original delegation and continue the parent task when the batch completes."
                }));
                self.commit_execution(parent.id, executor, control).await?;
                return Ok(());
            }
        }
    }

    async fn commit_execution(&self, agent: AgentId, executor: &Executor, control: &ExecutionControl) -> Result<()> {
        self.runner.store.commit_execution(self.task, agent, &executor.save_state(), control).await?;
        Ok(())
    }

    async fn execute_waiting_step(
        self: &Arc<Self>,
        parent: &AgentNode,
        executor: &mut Executor,
        step: crate::executor::ExecutorStep,
        control: &mut ExecutionControl,
        conversations: &crate::conversations::ConversationAccess<'_>,
        stop: &CancellationToken,
    ) -> Result<()> {
        let depth = control.pending_effects.len();
        if let Some(effect) = pending_effect(&step) {
            let description = self.runner.store.redact(&effect).await;
            control.pending_effects.push(PendingEffect { description, step: Some(step.clone()) });
            self.commit_execution(parent.id, executor, control).await?;
        }
        let interruptible = matches!(step, crate::executor::ExecutorStep::Run { .. } | crate::executor::ExecutorStep::GenerateImage { .. });
        if matches!(step, crate::executor::ExecutorStep::ListModels { .. }) {
            executor.set_delegation_models(self.wait(Some(stop), self.delegation_models()).await?);
        }
        let action = executor.execute_step(step, None, Some(conversations));
        let result = if interruptible {
            self.wait(Some(stop), async { Ok(action.await) }).await?
        } else {
            action.await
        };
        let (line, _) = result.map_err(|error| RoleError::new(error.to_string()))?;
        if executor.delegation().is_none() {
            control.pending_effects.truncate(depth);
        }
        self.commit_execution(parent.id, executor, control).await?;
        let mut telemetry = Telemetry::new(self.task, EventSeq::ZERO);
        for event in telemetry.ingest_line(&line)?.events {
            self.emit(parent.id, event.kind, event.executor_intent).await?;
        }
        if self.memory_enabled().await {
            if let Some((text, truncated)) = executor.latest_evidence() {
                let evidence = self.runner.store.memory_evidence_bounded(
                    self.task, "tool_observation", &text, truncated,
                ).await?;
                executor.set_latest_evidence_id(evidence.id);
            }
        }
        if let Some((kind, text)) = executor.latest_chat() {
            self.runner.store.role_message(
                self.task, parent.id, parent.parent_id.into_iter().collect(), kind, text, None,
            ).await?;
        }
        if let Some((tasks, integration_checks)) = executor.delegation() {
            let tasks = tasks.to_vec();
            for check in integration_checks {
                if !control.review.dod.checks.contains(check) { control.review.dod.checks.push(check.clone()); }
            }
            executor.track_workspace().await?;
            let step = executor.begin_delegation();
            self.commit_execution(parent.id, executor, control).await?;
            // The outer batch remains live. A genuinely independent new
            // batch may run without discarding its parent executor.
            let workspace = executor.workspace();
            let after = self.runner.store.latest_role_request(self.task, parent.id).await?;
            let result = Box::pin(self.delegate_with_chat(
                parent, &workspace, tasks, executor, after, control,
            )).await?;
            executor.finish_delegation(step, result);
        }
        control.pending_effects.truncate(depth);
        self.commit_execution(parent.id, executor, control).await?;
        Ok(())
    }
    async fn delegate(
        self: &Arc<Self>,
        parent: &AgentNode,
        workspace: &std::path::Path,
        tasks: Vec<DelegatedTask>,
        notices: Option<tokio::sync::mpsc::UnboundedSender<WaitingTrigger>>,
    ) -> Result<String> {
        let stop = self.runner.active_roles.token(parent.id).expect("delegating role is active");
        let source = Snapshot::capture_async(workspace.to_owned()).await?;
        let mut children = tokio::task::JoinSet::new();
        let mut observations = Vec::new();
        let mut reservations = DelegationReservations { active: &self.delegated_in_flight, ids: Vec::new() };
        for task in tasks {
            if stop.is_cancelled() || self.runner.cancel.load(Ordering::SeqCst) {
                break;
            }
            if self.runner.updating.load(Ordering::SeqCst) {
                observations.push(format!("{}：服务更新，子任务尚未启动。", task.title));
                continue;
            }
            let previous = if let Some(id) = task.resume_agent {
                match self.runner.store.agent(self.task, id).await {
                    Ok(node) if node.parent_id == Some(parent.id)
                        && node.role == AgentRole::from(task.role)
                        && matches!(node.status, AgentStatus::Succeeded | AgentStatus::Failed | AgentStatus::Cancelled)
                        && !self.delegated_in_flight.lock().unwrap().contains(&id) => Some(node),
                    _ => {
                        observations.push(format!("{}：不能继续该角色；必须是当前父角色已结束并完成合并处理的直接子角色。", task.title));
                        continue;
                    }
                }
            } else { None };
            let model_binding = match task.model {
                Some(model) => match self.delegated_binding(task.role.into(), &model).await? {
                    Some(binding) => Some(binding),
                    None => {
                        observations.push(format!(
                            "{}：已连接的模型服务未列出 {model}，子任务未启动。",
                            task.title
                        ));
                        continue;
                    }
                },
                None => previous.as_ref().and_then(|node| node.model_binding.clone()),
            };
            let id = previous.as_ref().map_or_else(AgentId::new, |node| node.id);
            if !reservations.reserve(id) {
                observations.push(format!("{}：角色已有未合并的委派。", task.title));
                continue;
            }
            let instruction = if let Some(previous) = &previous {
                if self.runner.store.context_state::<crate::executor::ExecutorState>(
                    self.task, id, "executor").await?.is_some() {
                    format!("Continue your previous assignment using the current role's durable history. Prior outcome: {}\nNew assignment: {}",
                        previous.result, task.instruction)
                } else {
                let activity = self.runner.store.retry_context(self.task, id).await?.activity;
                let recent = activity.iter().rev().take(6).rev().map(|message| {
                    message.content.chars().take(1000).collect::<String>()
                }).collect::<Vec<_>>().join("\n");
                format!(
                    "Continue your previous assignment using the current parent workspace. Prior instruction (historical): {}\nPrior outcome: {}\nRecent activity (historical, verify against current files): {}\nNew assignment: {}",
                    previous.instruction.chars().take(3000).collect::<String>(),
                    previous.result.chars().take(3000).collect::<String>(),
                    recent, task.instruction,
                )
                }
            } else { task.instruction };
            let retained = if previous.as_ref().is_some_and(|node| node.status != AgentStatus::Succeeded) {
                self.runner.store.context_state::<crate::workspace::ChildWorkspaceState>(
                    self.task, id, "child-workspace").await?.and_then(ChildWorkspace::reopen)
            } else { None };
            let mut checkout = match retained {
                Some(checkout) => checkout,
                None => ChildWorkspace::create_async(workspace.to_owned(), source.clone()).await?,
            };
            self.runner.store.put_context_state(self.task, id, "child-workspace", &checkout.state()).await?;
            let node = AgentNode {
                id,
                task_id: self.task,
                parent_id: Some(parent.id),
                role: task.role.into(),
                model_binding,
                title: task.title,
                instruction,
                verification: Some(task.dod),
                status: AgentStatus::Pending,
                result: format!("工作副本：{}", checkout.path().display()),
            };
            self.save_node(&node).await?;
            checkout.retain_if_interrupted();
            if previous.is_some() {
                self.runner.store.restore_role_deliveries(self.task, node.id).await?;
            }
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
            // Schedule descendants separately rather than polling the full tree on one stack.
            let context = Arc::clone(self);
            children.spawn(async move {
                let result = context.node(node.clone(), checkout.path().to_owned()).await;
                (node, checkout, result)
            });
        }
        // Keep each checkout until all workers are quiescent, then integrate serially.
        let mut finished = Vec::new();
        while let Some(child) = children.join_next().await {
            let (mut node, mut checkout, result) = child.map_err(|error| RoleError::new(format!("child execution failed: {error}")))?;
            // Only an unexpected terminal failure wakes the parent. Routine
            // progress and successful children do not spend another model call.
            if matches!(&result, Err(error) if !matches!(error,
                OrchestratorError::Cancelled | OrchestratorError::PausedForUpdate | OrchestratorError::BudgetExhausted))
            {
                let reason = result.unwrap_err();
                node.status = self.runner.store.agent(self.task, node.id).await?.status;
                node.result = format!("子任务未交付：{}\n{}",
                    crate::util::scrub(&reason.to_string()), checkout.recover_async().await).trim().to_owned();
                self.runner.store.interrupt_role_deliveries(self.task, node.id).await?;
                self.save_node(&node).await?;
                observations.push(format!("{} [{}]: {}", node.title, node.id, node.result));
                reservations.release(node.id);
                if !children.is_empty() && !self.runner.updating.load(Ordering::SeqCst) {
                    if let Some(notices) = &notices {
                        let _ = notices.send(WaitingTrigger::ChildFailed {
                            id: node.id, title: node.title, result: node.result.chars().take(4000).collect(),
                        });
                    }
                }
            } else {
                finished.push((node, checkout, result));
            }
        }
        for (mut node, mut checkout, result) in finished {
            let mut merged = false;
            let mut merge_failed = false;
            let worker_succeeded = result.is_ok();
            let result = match result {
                Ok(ReviewedCompletion { summary, revision }) if !stop.is_cancelled() && !self.runner.cancel.load(Ordering::SeqCst) => {
                    match checkout.integrate_async(workspace.to_owned()).await {
                        Ok(()) => {
                            self.runner.store.complete_role_deliveries(self.task, node.id, revision).await?;
                            merged = true;
                            format!("{summary}\n子任务已合并")
                        },
                        Err(error) => {
                            merge_failed = true;
                            let recovery = checkout.recover_async().await;
                            format!("{summary}\n未合并：{error}\n{recovery}")
                        }
                    }
                }
                Ok(ReviewedCompletion { summary, .. }) => format!("{summary}\n{}", checkout.recover_async().await),
                Err(error) => format!(
                    "子任务未交付：{}\n{}",
                    crate::util::scrub(&error.to_string()),
                    checkout.recover_async().await,
                ),
            };
            node.status = if merged { AgentStatus::Succeeded }
                else if merge_failed { AgentStatus::Failed }
                else if worker_succeeded { AgentStatus::Cancelled }
                else { self.runner.store.agent(self.task, node.id).await?.status };
            node.result = result.trim().to_owned();
            if !merged {
                self.runner.store.interrupt_role_deliveries(self.task, node.id).await?;
            }
            self.save_node(&node).await?;
            observations.push(format!("{} [{}]: {}", node.title, node.id, node.result));
        }
        self.check_budget().await?;
        if stop.is_cancelled() {
            return Err(OrchestratorError::Cancelled);
        }
        Ok(observations.join("\n"))
    }
}
