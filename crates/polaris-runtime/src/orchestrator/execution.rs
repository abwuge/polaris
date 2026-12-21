//! Command-tree execution and delivery.
use std::collections::HashSet;
use sha2::Digest;

use super::*;
use crate::executor::DelegationResult;
use crate::verification::{CheckResult, ReviewVerdict};

struct GenerationStatusGuard {
    store: Arc<crate::Store>,
    task: TaskId,
    agent: AgentId,
}

impl GenerationStatusGuard {
    fn new(
        store: Arc<crate::Store>,
        task: TaskId,
        agent: AgentId,
        status: String,
        detail: Option<String>,
    ) -> Self {
        store.generation_progress(task, agent, status, String::new(), detail);
        Self { store, task, agent }
    }
}

impl Drop for GenerationStatusGuard {
    fn drop(&mut self) {
        self.store
            .generation_progress(self.task, self.agent, String::new(), String::new(), None);
    }
}

fn pending_effect(step: &crate::executor::ExecutorStep) -> Option<String> {
    use crate::executor::ExecutorStep;
    match step {
        ExecutorStep::GenerateImage { filename, intent, .. } => Some(format!("generate image {filename:?}; intent: {intent}")),
        ExecutorStep::PluginTool { exposed_name, intent, .. } => Some(format!("plugin tool {exposed_name:?}; intent: {intent}")),
        ExecutorStep::Run { command, intent, .. } => Some(format!("shell command {command:?}; intent: {intent}")),
        ExecutorStep::Edit { file, intent, .. } | ExecutorStep::Replace { file, intent, .. } => Some(format!("edit {file:?}; intent: {intent}")),
        ExecutorStep::Delegate { tasks, intent, .. } => Some(format!("delegate {} tasks; intent: {intent}", tasks.len())),
        ExecutorStep::Conversation {
            action: crate::conversations::ConversationAction::Send { .. }
                | crate::conversations::ConversationAction::RecordTodo { .. }
                | crate::conversations::ConversationAction::UpdateTodo { .. }
                | crate::conversations::ConversationAction::AutonomousPublishItem { .. }
                | crate::conversations::ConversationAction::AutonomousUpdateSettings { .. }
                | crate::conversations::ConversationAction::AutonomousSetWorkspacePolicy { .. }
                | crate::conversations::ConversationAction::AutonomousSetLongTermTask { .. }
                | crate::conversations::ConversationAction::AutonomousResolveItem { .. }
                | crate::conversations::ConversationAction::StartTask { .. }
                | crate::conversations::ConversationAction::StopTask { .. },
            intent,
        } => Some(format!("conversation action; intent: {intent}")),
        _ => None,
    }
}

fn running_step_summary(step: &crate::executor::ExecutorStep) -> Option<String> {
    use crate::executor::ExecutorStep;
    let pick = |intent: &str, fallback: String| {
        let trimmed = intent.trim();
        if trimmed.is_empty() { fallback } else { trimmed.to_owned() }
    };
    match step {
        ExecutorStep::Read { file, intent, .. } => Some(pick(intent, format!("读取 {file}"))),
        ExecutorStep::Inspect { path, intent, .. } => Some(pick(intent, format!("检查 {path}"))),
        ExecutorStep::Edit { file, intent, .. } | ExecutorStep::Replace { file, intent, .. } => {
            Some(pick(intent, format!("修改 {file}")))
        }
        ExecutorStep::Run { intent, .. } => Some(pick(intent, "运行命令".into())),
        ExecutorStep::GenerateImage { filename, intent, .. } => Some(pick(intent, format!("生成图像 {filename}"))),
        ExecutorStep::PluginTool { exposed_name, intent, .. } => Some(pick(intent, format!("调用插件工具 {exposed_name}"))),
        ExecutorStep::ListModels { intent } => Some(pick(intent, "查询可委派模型".into())),
        ExecutorStep::Conversation { intent, .. } => Some(pick(intent, "查询对话与待办".into())),
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct ReviewedCompletion {
    summary: String,
    passed_branch_checks: Vec<String>,
    revision: u64,
    pub(super) preserved_status: Option<TaskStatus>,
}

#[derive(Clone, Serialize, Deserialize)]
struct RejectedDelivery {
    summary: String,
    fingerprint: Option<[u8; 32]>,
    check_gap: bool,
    checks: Vec<String>,
    tool_output: HashSet<String>,
    reason: String,
    user_seq: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct PendingEffect {
    description: String,
}

fn artifacts_signature(artifacts: &[crate::artifacts::PreparedArtifact]) -> String {
    let meta: Vec<_> = artifacts
        .iter()
        .map(|a| {
            (
                a.reference.name.as_str(),
                a.reference.mime.as_str(),
                a.reference.size_bytes,
                a.reference.sha256.as_str(),
            )
        })
        .collect();
    crate::util::hash(&serde_json::to_string(&meta).unwrap_or_default())
}

#[derive(Clone, Serialize, Deserialize)]
struct PublishedReply {
    message_id: uuid::Uuid,
    summary_hash: String,
    #[serde(default)]
    artifacts_hash: String,
    #[serde(default)]
    summary: String,
    user_seq: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct ReviewProgress {
    revisions: u64,
    // Inherited assignment contract and current operation obligations are separate.
    dod: Verification,
    #[serde(default)]
    operations: crate::verification::OperationVerification,
    #[serde(default)]
    requested: Verification,
    reasoning_effort: Option<polaris_core::ReasoningEffort>,
    rejected: Option<RejectedDelivery>,
    reviewed_text_revision: bool,
    proposal: Option<(String, u64)>,
    #[serde(default)]
    published_reply: Option<PublishedReply>,
    #[serde(default)]
    superseded_replies: Vec<PublishedReply>,
    // Stored atomically in CHECK_STREAM, never reconstructed from the chat log.
    #[serde(skip)]
    acceptance_checks: Vec<crate::verification::CheckResult>,
    receipt_revision: Option<(Option<[u8; 32]>, u64)>,
    unresolved_revision: Option<Vec<(String, i64)>>,
    outcome: Option<ReviewVerdict>,
    #[serde(default)]
    reviewed_signature: Option<String>,
}

impl ReviewProgress {
    fn clear_proposal(&mut self) {
        self.proposal = None;
        self.outcome = None;
        self.published_reply = None;
    }

    fn verification(&self, preserve_prior: bool) -> Verification {
        let mut result = if preserve_prior { Verification::default() } else { self.dod.clone() };
        for check in &self.requested.checks {
            if !result.checks.contains(check) { result.checks.push(check.clone()); }
        }
        for criterion in &self.requested.criteria {
            if !result.criteria.contains(criterion) { result.criteria.push(criterion.clone()); }
        }
        result
    }

    fn begin_operation(&mut self, step: &crate::executor::ExecutorStep) {
        use crate::executor::ExecutorStep;
        self.operations.begin(step);
        // A command is an observation, never a standing instruction. Compare the
        // actual workspace and request when using its receipt. Later operations
        // (including external effects) remain visible in the review timeline.
        self.outcome = None;
        if let ExecutorStep::Run { command, required: true, .. } = step {
            if !self.requested.checks.contains(command) { self.requested.checks.push(command.clone()); }
        }
    }

    fn apply_review_preferences(
        &mut self, criteria: Vec<String>, effort: Option<polaris_core::ReasoningEffort>,
    ) {
        if effort.is_some() && effort != self.reasoning_effort {
            self.reasoning_effort = effort;
            self.outcome = None;
        }
        for criterion in criteria {
            if !self.requested.criteria.contains(&criterion) {
                self.requested.criteria.push(criterion);
                self.outcome = None;
            }
        }
    }

    fn review_signature(
        fingerprint: Option<[u8;32]>, user_seq: u64, verification: &Verification, summary: &str,
        worktree: Option<&crate::worktree::WorktreeApproval>,
    ) -> String {
        crate::util::hash(&serde_json::json!({
            "fingerprint": fingerprint, "request":user_seq, "verification":verification, "proposal":summary, "worktree":worktree,
        }).to_string())
    }

    fn retain_current_checks(&mut self, executor: &mut Executor, fingerprint: Option<[u8;32]>, user_seq: u64) {
        if self.receipt_revision.is_some_and(|revision| revision != (fingerprint, user_seq)) {
            self.acceptance_checks.clear();
            self.receipt_revision = None;
            self.outcome = None;
            executor.stage_checks(&[]);
        }
    }

    fn record_check(&mut self, executor: &mut Executor, result: crate::CheckResult, fingerprint: Option<[u8;32]>, user_seq: u64) {
        self.retain_current_checks(executor, fingerprint, user_seq);
        self.acceptance_checks.retain(|check| check.command != result.command);
        self.acceptance_checks.push(result);
        self.receipt_revision = Some((fingerprint, user_seq));
        executor.stage_checks(&self.acceptance_checks);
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
    #[serde(default)]
    midrun: crate::qa::midrun::MidrunAuditTracker,
}

impl ExecutionControl {
    fn new(round: uuid::Uuid, node: &AgentNode) -> Self {
        Self { round, assignment: node.instruction.clone(), pending_effects: Vec::new(),
            review: ReviewProgress { dod: node.verification.clone().unwrap_or_default(), ..Default::default() },
            midrun: crate::qa::midrun::MidrunAuditTracker::default() }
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
    Addressed(Box<ChatMessage>),
    ChildFailed { id: AgentId, title: String, result: String },
    ChildQuiet(Vec<(AgentId, u64)>),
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
        discovery: Option<Arc<Discovery>>,
    ) -> BoxFuture<'a, Result<ReviewedCompletion>> {
        Box::pin(async move {
            let role = self.runner.active_roles.register(&node, &self.runner.cancel);
            let previous_node = if node.id == self.root {
                self.round.prior_root.clone().unwrap_or_else(|| node.clone())
            } else { node.clone() };
            node.clear_waiting(AgentStatus::Running);
            self.save_node(&node).await?;
            let recovery_path = workspace.display().to_string();
            // Keep the large role execution state off the worker stack.
            let result = Box::pin(self.node_inner(&mut node, workspace, &role.stop, discovery)).await;
            let cancelled = {
                let mut roles = role.roles.0.lock().unwrap();
                roles.remove(&node.id);
                role.stop.is_cancelled()
            };
            let result = if cancelled && !(node.id == self.root && result.is_ok()) {
                Err(OrchestratorError::Cancelled)
            } else { result };
            if result.is_err() && !matches!(&result, Err(OrchestratorError::PausedForUpdate)) {
                if let Some(dispatch) = &self.runner.chat_dispatch {
                    let owner = TaskOwner { task_id: self.task, agent_id: node.id };
                    for child in self.runner.store.owned_tasks(owner).await? {
                        if matches!(child.status, TaskStatus::Pending | TaskStatus::Running) {
                            dispatch(child.id, crate::TaskDispatch::Stop);
                        }
                    }
                }
            }
            match &result {
                Ok(completion) if node.id == self.root && completion.preserved_status.is_some() => {
                    node = previous_node;
                }
                Ok(completion) => {
                    let summary = &completion.summary;
                    // A child has proposed a valid result, but has not yet
                    // delivered to the parent until its checkout merges.
                    if let Some(parent_id) = node.parent_id {
                        let parent_title = self
                            .runner
                            .store
                            .agent(self.task, parent_id)
                            .await
                            .ok()
                            .map(|parent| parent.title);
                        node.set_waiting(AgentWaitReason::Merge, parent_title);
                        node.result = format!("{summary}\n待合并；工作副本：{recovery_path}");
                    } else {
                        node.clear_waiting(AgentStatus::Succeeded);
                        node.result = summary.clone();
                    }
                }
                Err(OrchestratorError::PausedForUpdate) if node.id == self.root && self.previous_status.is_some() => {
                    node = previous_node;
                }
                Err(OrchestratorError::PausedForUpdate) if node.id == self.root => {
                    node.clear_waiting(AgentStatus::Pending);
                }
                Err(OrchestratorError::PausedForUpdate) => {
                    node.clear_waiting(AgentStatus::Cancelled);
                }
                Err(OrchestratorError::Cancelled | OrchestratorError::BudgetExhausted) => {
                    node.clear_waiting(AgentStatus::Cancelled);
                }
                Err(e) => {
                    node.clear_waiting(AgentStatus::Failed);
                    node.result = crate::util::scrub(&e.to_string());
                    if node.parent_id.is_some() {
                        node.result.push_str(&format!("\n工作副本：{recovery_path}"));
                    }
                }
            }
            if node.id == self.root && result.is_ok() {
                if node.status != AgentStatus::Waiting {
                    node.wait_reason = None;
                    node.wait_target = None;
                }
                self.runner.active_roles.touch(node.id, node.status);
                self.emit(node.id, EventKind::AgentChanged { node }, None).await?;
            } else {
                self.save_node(&node).await?;
            }
            result
        })
    }
    async fn request_revision(&self, node: &AgentNode) -> Result<u64> {
        if node.id == self.root {
            Ok(self.runner.store.latest_root_request(self.task, node.id).await?)
        } else {
            Ok(self.runner.store.latest_role_request(self.task, node.id).await?)
        }
    }

    async fn apply_armed_model_switch(
        self: &Arc<Self>,
        node: &mut AgentNode,
        binding: Option<&mut RoleClient>,
        executor: &mut Executor,
        artifact_staging: &std::path::Path,
    ) -> Result<bool> {
        if node.id != self.root {
            return Ok(false);
        }
        let Some(selection) = self.runner.config.roles.dynamic_models() else {
            return Ok(false);
        };
        let Some(plan) = self.runner.store.task_model_plan(self.task).await? else {
            return Ok(false);
        };
        let Some(pending) = plan.pending_switch.filter(|switch| switch.armed) else {
            return Ok(false);
        };
        let mut role_settings = polaris_core::RoleSettings {
            profile_id: pending.connection_id.clone(),
            model_override: pending.model.clone(),
            reasoning_effort: Some(pending.reasoning_effort.clone()),
        };
        let new_binding = selection
            .models
            .binding_with_effort(&role_settings, &pending.reasoning_effort)
            .await
            .map_err(|error| RoleError::new(error.to_string()))?;
        if self.allowance.is_some() && new_binding.client.agent().is_some() {
            return Err(RoleError::new("代理连接无法保证任务 token 上限").into());
        }
        role_settings.model_override.clone_from(&new_binding.model.id);
        role_settings.reasoning_effort = Some(new_binding.model.effort.clone());
        let limits = selection
            .models
            .limits_for_profile(&role_settings.profile_id, &new_binding.model.id)
            .await;
        let economy = self.economy_worker(node.role, Some(&role_settings), &new_binding.model).await;
        let raw_client = new_binding
            .client
            .execution_session()
            .unwrap_or_else(|| new_binding.client.clone());
        let scoped = self.runner.scoped_client(
            self.task,
            node,
            raw_client,
            self.allowance.clone(),
            limits,
        );
        executor.hot_swap_model(
            &role_settings.profile_id,
            scoped,
            new_binding.model.clone(),
            limits,
            Some(&selection.settings),
            economy,
            Some((
                new_binding.client.clone(),
                artifact_staging.to_path_buf(),
                self.allowance.is_some(),
            )),
        );
        self.runner
            .store
            .commit_task_assistant_model(self.task, &role_settings, &new_binding.model.effort)
            .await?;
        node.model_binding = Some(role_settings);
        self.save_node(node).await?;
        if let Some(current) = binding {
            *current = new_binding.clone();
        }
        self.role_event(
            node,
            &new_binding.model,
            RoleStatus::Running,
            format!("已切换模型为 {}", new_binding.model.id),
            TokenUsage::default(),
        )
        .await?;
        (selection.changed)(self.task);
        executor.checkpoint(None::<&()>, None).await?;
        Ok(true)
    }

    async fn node_inner(
        self: &Arc<Self>,
        node: &mut AgentNode,
        workspace: PathBuf,
        stop: &CancellationToken,
        discovery: Option<Arc<Discovery>>,
    ) -> Result<ReviewedCompletion> {
        let mut binding = self.wait_model(Some(stop), self.node_binding(node)).await?;
        let is_root = node.id == self.root;
        let followup = self
            .root_followup
            .as_ref()
            .filter(|_| node.parent_id.is_none());
        let goal = followup.map_or(&node.instruction, |(original, _)| original);
        let stored_control = self.runner.store.context_state::<ExecutionControl>(
            self.task, node.id, "execution").await?;
        let artifact_staging = self.runner.store.artifact_staging(self.task, self.round.id);
        let interrupted = stored_control.as_ref().and_then(ExecutionControl::interrupted_effects);
        let had_checks = stored_control.as_ref().is_some_and(|control| control.review.receipt_revision.is_some());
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
        let limits = self.model_limits(node, &binding.model).await;
        let mut executor = Executor::new(
            self.runner.scoped_client(self.task, node, client, self.allowance.clone(), limits),
            binding.model.clone(), workspace.clone(), goal.clone(),
            control.review.dod.criteria.iter().cloned().chain(
                control.review.dod.checks.iter().map(|check|
                    format!("Assigned verification (decide how to verify safely before delivery): {check}"))
            ).collect(),
        )
        .with_context(self.runner.config.context.clone())
        .with_tools(self.runner.tools.clone())
        .with_agent(node.id)
        .with_durable_context(self.runner.store.clone(), self.task, node.id);
        executor.model_limits = limits;
        if let Some(roles) = self.runner.config.roles.dynamic_models() {
            executor.configure_prompt(&roles.settings);
        }
        if node.parent_id.is_some() {
            let ids = self.runner.store.context_state(self.task,node.id,"inherited-activity").await?.unwrap_or_default();
            executor.inherit_activity(ids);
        }
        executor = executor.with_role(node.role).with_conversations();
        if self.memory_enabled().await { executor.enable_memory(); }
        let request_title = is_root && !self.review_saved_work;
        let has_saved = executor.restore_context().await?;
        if is_root {
            let active_profile_id = node
                .model_binding
                .as_ref()
                .map(|b| b.profile_id.as_str())
                .filter(|id| !id.is_empty())
                .or_else(|| {
                    self.runner
                        .config
                        .roles
                        .dynamic_models()
                        .map(|roles| roles.primary.id.as_str())
                })
                .unwrap_or_default()
                .to_owned();
            executor
                .reconcile_model_binding(
                    &active_profile_id,
                    self.runner.config.roles.dynamic_models().map(|r| &r.settings),
                )
                .await?;
        }
        // Synchronize the live economy worker after checkpoint restoration and
        // model binding reconciliation so restored prompts never drift.
        executor.set_economy_worker(
            self.economy_worker(node.role, node.model_binding.as_ref(), &binding.model).await,
        );
        // Native generation reserves each call against the task allowance.
        // An external agent session only reports a total when it finishes.
        let can_share = !has_saved && (self.allowance.is_none() || binding.client.agent().is_none());
        if let Some(shared) = discovery {
            if can_share {
                self.wait_model(Some(stop), Box::pin(shared.join(self, node, &binding, &mut executor))).await?;
            } else {
                let reason = if has_saved {
                    "has_saved_context"
                } else {
                    "agent_provider_with_token_budget"
                };
                tracing::info!(
                    task = %self.task,
                    agent = %node.id,
                    title = %node.title,
                    model = %binding.model.id,
                    reason,
                    "skipped shared discovery join"
                );
            }
        }
        if has_saved {
            if !same_assignment {
                executor.start_assignment().await?;
            } else {
                executor.restore_baseline().await?;
            }
            if let Some((_, context)) = followup {
                executor.continue_from_state(context.clone());
            } else if !is_root && !same_assignment {
                executor.continue_from_state(format!("Current assignment (continue the same role, not a new role): {}\nCurrent verification: {}",
                    node.instruction, serde_json::to_string(&node.verification).unwrap_or_default()));
            }
        } else if let Some((_, context)) = followup {
            executor = executor.with_followup(context.clone());
        }
        if is_root {
            if let Some(need)=&self.root_need{executor.set_root_need(need);}
            else if followup.is_some() { executor.ensure_assignment_need(goal); }
        }else{executor.set_assignment_need(node.instruction.clone());}
        if self.all_roles {
            executor.append_context(format!(
                "The user selected {} with reasoning effort {} for all roles in this task. Omit model and reasoning overrides when delegating or requesting review.",
                binding.model.id, binding.model.effort.as_str()));
        }
        if is_root && !has_saved {
            executor.append_context(format!("Current task_id: {}", self.task));
        } else if !is_root && !has_saved {
            if let Some(lang) = self.runner.store.preferred_user_language(self.task, &[]).await? {
                executor.append_context(format!(
                    "Preferred user language: {lang}. Use this language for all natural-language communication across roles and tools (preserving exact paths, symbols, commands and quotes)."
                ));
            }
        }
        if is_root {
            executor.configure_visual_tool(binding.client.clone(), artifact_staging.clone(), !same_assignment, self.allowance.is_some());
        }
        if is_root && !same_assignment {
            if let Some(wt) = self.active_worktree.as_ref() {
                executor.append_context(crate::worktree::worktree_context_notice(wt));
            }
            let limits = self.runner.config.files;
            let preview_note = if self.runner.config.preview_formats.is_empty() {
                "PNG, JPEG and WebP render inline; other formats are downloadable.".to_owned()
            } else {
                format!(
                    "PNG, JPEG and WebP render inline; {} can be previewed interactively in Polaris; other formats are downloadable.",
                    self.runner.config.preview_formats.join(", ")
                )
            };
            executor.append_context(format!(
                "For a requested file or visual deliverable, create the actual files in this turn's private output directory (create it when needed): {}. Use deliver with the files (up to {} files, {} MiB each, {} MiB total); never send local filesystem links. Existing files in the workspace can also be delivered. {}",
                artifact_staging.display(),
                limits.max_files,
                limits.max_file_mib,
                limits.max_total_mib,
                preview_note
            ));
        }
        if had_checks {
            if same_assignment && interrupted.is_none() {
                control.review.acceptance_checks = self.runner.store
                    .context_state(self.task, node.id, crate::store::CHECK_STREAM).await?.unwrap_or_default();
                if control.review.acceptance_checks.is_empty() {
                    // No saved command is authority to rerun it. Require fresh
                    // review of the missing receipt before accepting the work.
                    control.review.receipt_revision = None;
                    control.review.outcome = None;
                    control.review.operations.require("check receipt unavailable on recovery");
                }
            } else {
                executor.stage_checks(&[]);
            }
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
            control.review.receipt_revision = None;
            control.pending_effects.clear();
        }
        tracing::info!(task_id=%self.task, agent_id=%node.id, has_saved, same_assignment,
            "opened durable role execution context");
        let is_autonomous_cycle = if is_root {
            self.runner
                .store
                .task_autonomous_display(self.task)
                .await
                .ok()
                .is_some_and(|(autonomous, kind, _)| {
                    crate::autonomous::detect_autonomous_kind(autonomous, kind.as_deref(), goal)
                        == Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE)
                })
        } else {
            false
        };
        if is_autonomous_cycle
            && self
                .runner
                .store
                .is_task_autonomous_background(self.task)
                .await
                .unwrap_or(false)
        {
            executor.set_autonomous_patrol(true);
        }
        let mut title = if node.id == self.root {
            self.runner.store.task_title(self.task).await.unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read task title");
                None
            })
        } else {
            None
        };
        if request_title {
            if followup.is_some() {
                executor.request_task_title(true, title.as_deref());
            } else if is_autonomous_cycle {
                if !same_assignment || !executor.has_deferred_title_request() {
                    executor.request_deferred_task_title();
                }
            } else if title.is_none() {
                executor.request_task_title(false, None);
            }
        }
        if is_root && followup.is_some() {
            if let Ok(Some(long_term)) = self.runner.store.task_long_term(self.task).await {
                executor.append_context(format!(
                    "Long-term task tracking is currently active (focus: {}). Update focus with autonomous_set_long_term_task as stages progress, or set enabled: false once remaining work and delayed effects are verified.",
                    long_term.focus
                ));
            }
        }
        let conversations = crate::conversations::ConversationAccess {
            store: &self.runner.store,
            current: self.task,
            agent: node.id,
            dispatch: self.runner.chat_dispatch.as_deref(),
        };
        crate::state_awareness::inject_on_resume_and_record(
            &self.runner.store,
            self.task,
            node.id,
            &workspace,
            has_saved,
            self.round.started_at,
            &mut executor,
        )
        .await;
        if is_root {
            let _ = self
                .runner
                .store
                .clear_worktree_pending_integration(self.task)
                .await;
            if let Ok(Some(conflict_notice)) = self
                .runner
                .store
                .take_worktree_conflict_notice(self.task)
                .await
            {
                executor.inject_intervention(conflict_notice);
            }
        }
        executor.checkpoint(Some(&control), None).await?;
        let review_saved_work = is_root && self.review_saved_work;
        let mut restored_preview = control.review.published_reply.as_ref().map(|p| p.message_id);
        let mut project_peers = crate::project_peers::ProjectPeers::default();
        let mut pending_review = None;
        let mut deferred_worktree_cleanup: Option<Option<crate::worktree::IntegrationOutcome>> = None;
        let result = async {
            loop {
                // Only the next pass following a committed independent check
                // may resume this subject's live reviewer.
                let previous_review = pending_review.take();
                self.check_budget().await?;
                self.check_request_admission()?;
                if node.id == self.root {
                    self.process_chat().await?;
                    self.apply_armed_model_switch(
                        node,
                        Some(&mut binding),
                        &mut executor,
                        &artifact_staging,
                    )
                    .await?;
                    binding.model = executor.model().clone();
                }
                let (completion, user_seq) = if let Some((summary, user_seq)) = control.review.proposal.clone() {
                    (Some(summary), user_seq)
                } else {
                    if node.status == AgentStatus::Waiting {
                        node.clear_waiting(AgentStatus::Running);
                        self.save_node(node).await?;
                    }
                    let user_seq = self.request_revision(node).await?;
                    executor.observe_request(user_seq).await;
                    executor.process_user_safety_messages(user_seq).await;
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
                            if let Some(observations) = executor.take_evidence_observations() {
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
                    let decision = self.wait_model(Some(stop), async {
                        if let Some(parent) = node.parent_id {
                            match project_peers.team_update(&self.runner.store, self.task, node.id, parent).await {
                                Ok(Some(message)) => executor.append_context(message),
                                Ok(None) => {}
                                Err(error) => tracing::warn!(%error, "could not read current task members"),
                            }
                        }
                        match project_peers.snapshot(&self.runner.store, self.task).await {
                            Ok(snapshot) => executor.update_project_peers(snapshot),
                            Err(error) => tracing::warn!(%error, "could not read project peers"),
                        }
                        self.check_request_admission()?;
                        executor.task_tokens_left=self.runner.config.budget.max_tokens;
                        if let Some(left)=&mut executor.task_tokens_left { *left=left.saturating_sub(self.usage.lock().await.tokens_used); }
                        Ok(executor.decide_step(reflection.as_ref().map(|r| r as &dyn crate::executor::StepExtension)).await)
                    }).await;
                    let (plan, changes) = match decision {
                        Ok(Ok(result)) => result,
                        Ok(Err(error)) => {
                            let tokens = executor.take_usage();
                            self.charge(tokens, 0).await?;
                            self.role_event(node, &binding.model, RoleStatus::Failed,
                                crate::util::scrub(&error.to_string()), tokens).await?;
                            if matches!(error, crate::executor::ExecutorError::Llm(crate::llm::LlmError::TaskBudget { .. })) {
                                return Err(OrchestratorError::Blocked(error.to_string()));
                            }
                            return Err(RoleError::new(error.to_string()).into());
                        }
                        Err(error) => {
                            self.charge_interrupted(node, &binding.model, executor.take_usage(), 0, &error).await?;
                            return Err(error);
                        }
                    };
                    let completion = Box::pin(self.execute_plan(
                        node, &mut executor, plan, &mut control, &conversations,
                        stop, user_seq, TokenUsage::default(), false,
                    )).await?;
                    let explicit_title = executor.take_task_title();
                    let published_title = executor.take_published_autonomous_title();
                    let title_candidate = explicit_title.or_else(|| {
                        (is_autonomous_cycle && followup.is_none() && title.is_none())
                            .then_some(published_title)
                            .flatten()
                    });
                    if let Some(candidate) = title_candidate {
                        if title.as_ref() != Some(&candidate) {
                            match self.emit(node.id, EventKind::TaskTitleChanged { title: candidate.clone() }, None).await {
                                Ok(_) => title = Some(candidate),
                                Err(error) => tracing::warn!(%error, "could not save task title"),
                            }
                        }
                    }
                    if let (Some(memory), Some(checkpoint), Some(changes)) =
                        (&self.runner.memory, reflection, changes)
                    {
                        if let Err(error) = memory.queue_live_reflection(self.task, checkpoint, changes).await {
                            tracing::warn!(%error, "could not queue live reflection");
                        }
                    }
                    (completion, user_seq)
                };
                if let Some(summary) = completion {
                    if executor.last_step_blocked() {
                        executor.clear_preview();
                        if is_root {
                            let trimmed = summary.trim();
                            let concise = summarize_pause_reason(trimmed);
                            if !trimmed.is_empty() && (trimmed.contains('\n') || trimmed != concise) {
                                if let Err(error) = self
                                    .runner
                                    .store
                                    .publish_blocked_explanation(self.task, node.id, trimmed)
                                    .await
                                {
                                    tracing::warn!(%error, "could not publish blocked explanation to chat");
                                }
                            }
                            return Err(OrchestratorError::Blocked(concise));
                        }
                        return Err(OrchestratorError::Blocked(summary));
                    }
                    // The executor has exited. Time spent waiting for independent
                    // checks or QA is not a stall. The next executor step re-arms it.
                    self.runner.active_roles.touch(node.id, AgentStatus::Waiting);
                    // Independent execution is part of the creating role's
                    // work, not a detached top-level task. Let it finish while
                    // servicing messages, then require a fresh completion decision.
                    let owner = TaskOwner { task_id: self.task, agent_id: node.id };
                    let mut active_child = self.runner.store.owned_tasks(owner).await?.into_iter()
                        .find(|child| matches!(child.status, TaskStatus::Pending | TaskStatus::Running));
                    if is_root && active_child.is_none() {
                        for id in self.runner.store.task_subtree(self.task).await?.into_iter().filter(|id|*id!=self.task) {
                            let (child, _) = self.runner.store.get_task(id).await?;
                            if matches!(child.status, TaskStatus::Pending | TaskStatus::Running) {
                                active_child = Some(child);
                                break;
                            }
                        }
                    }
                    if let Some(child) = active_child {
                        executor.clear_preview();
                        control.review.clear_proposal();
                        executor.checkpoint(Some(&control), None).await?;
                        let status = Box::pin(self.wait_owned_task(node, &mut executor, user_seq, &mut control, child.id, false)).await?;
                        executor.inject_intervention(format!("Independent child {} ended with status {:?}. Inspect its actual result (await_task for your own child, or the conversation evidence for a descendant) and verify that the original goal is satisfied before delivery.", child.id, status));
                        executor.checkpoint(Some(&control), None).await?;
                        continue;
                    }
                    let answer_status = if executor.preserves_previous_outcome() && is_root { self.previous_status } else { None };
                    // Response disposition controls only whether an earlier task
                    // outcome is preserved. All terminal forms share the same
                    // operation and check obligations below.
                    if is_root && answer_status.is_none() {
                        self.process_chat().await?;
                        let unfinished = self.runner.store.interrupted_members(self.task, node.id, self.chat_start).await?;
                        if !unfinished.is_empty() {
                            executor.clear_preview();
                            let reason = format!("仍有未完成的成员请求（角色 ID、消息序号）：{}。继续原角色处理这些请求，核验实际执行和合并；不得代答或把未完成请求标为成功。",
                                serde_json::to_string(&unfinished).unwrap_or_default());
                            if control.review.unresolved_revision.as_ref() == Some(&unfinished) {
                                control.review.clear_proposal();
                                executor.inject_intervention(reason.clone());
                                executor.checkpoint(Some(&control), None).await?;
                                return Err(OrchestratorError::Blocked(reason));
                            }
                            control.review.unresolved_revision = Some(unfinished);
                            executor.inject_intervention(reason);
                            control.review.clear_proposal();
                            executor.checkpoint(Some(&control), None).await?;
                            continue;
                        }
                        control.review.unresolved_revision = None;
                    }
                    control.review.proposal = Some((summary.clone(), user_seq));
                    let review_verification = control.review.verification(answer_status.is_some());
                    // Keep a baseline even for an initially read-only child
                    // with local checks, so concurrent source edits invalidate
                    // a retained successful result.
                    if !review_verification.checks.is_empty() {
                        executor.track_workspace().await?;
                    }
                    let reviewed_tree = self.active_worktree.as_ref()
                        .filter(|_| is_root && answer_status.is_none());
                    let approval = if let Some(wt) = reviewed_tree {
                        Some(crate::worktree::WorktreeApproval::capture(wt).await
                            .map_err(|error| OrchestratorError::Blocked(error.to_string()))?)
                    } else { None };
                    let evidence = executor.workspace_evidence().await?;
                    let mut fingerprint = evidence.as_ref().map(|e| e.fingerprint);
                    let artifacts = if let Some(files) = executor.delivery_files() {
                        if !is_root {
                            executor.clear_preview();
                            executor.inject_intervention("Only the root assistant can deliver files to the user. Return their paths to your parent using done.".into());
                            control.review.clear_proposal();
                            executor.checkpoint(Some(&control), None).await?;
                            continue;
                        }
                        match crate::artifacts::prepare_artifacts(
                            workspace.clone(),
                            artifact_staging.clone(),
                            files.to_vec(),
                            self.runner.config.files,
                        )
                        .await
                        {
                            Ok(artifacts) => artifacts,
                            Err(error) => {
                                executor.clear_preview();
                                executor.inject_intervention(format!("File delivery failed validation: {error}. Correct the files or paths and use deliver again. No attachment was delivered."));
                                control.review.clear_proposal();
                                executor.checkpoint(Some(&control), None).await?;
                                continue;
                            }
                        }
                    } else { Vec::new() };
                    // Determine the minimum verification from actual operations.
                    // A plain answer does not have a concrete completion claim;
                    // a claimed work completion with no receipt is unsubstantiated.
                    let unsupported_claim = executor.claims_work_completed() && artifacts.is_empty()
                        && !control.review.operations.has_effect() && evidence.is_none()
                        && review_verification.checks.is_empty();
                    let mut review_reasons = control.review.operations.review_reasons(evidence.as_ref(), !review_verification.checks.is_empty());
                    if !is_root { review_reasons.push("delegated assignment".into()); }
                    if !review_verification.criteria.is_empty() { review_reasons.push("explicit semantic criteria".into()); }
                    if review_saved_work && answer_status.is_none() { review_reasons.push("recovery of unfinished work".into()); }
                    if unsupported_claim { review_reasons.push("completion claim without supporting operation evidence".into()); }
                    if control.review.rejected.as_ref().is_some_and(|previous| previous.user_seq == user_seq) {
                        review_reasons.push("unresolved independent review rejection".into());
                    }
                    let independent = !review_reasons.is_empty();
                    let requires_verification = independent || !review_verification.checks.is_empty()
                        || control.review.operations.has_effect() || evidence.is_some();
                    tracing::info!(task_id=%self.task, agent_id=%node.id, ?review_reasons,
                        checks=review_verification.checks.len(), "delivery verification requirements");
                    let mut tool_output = Vec::new();
                    let outcome = if !requires_verification { None } else {
                        if self.request_revision(node).await? != user_seq {
                            control.review.clear_proposal();
                            executor.checkpoint(Some(&control), None).await?;
                            continue;
                        }
                        fingerprint = delivery_fingerprint(fingerprint, &artifacts);
                        let workspace_fingerprint = evidence.as_ref().map(|e| e.fingerprint);
                        control.review.retain_current_checks(&mut executor, workspace_fingerprint, user_seq);
                        let signature = ReviewProgress::review_signature(
                            fingerprint, user_seq, &review_verification, &summary, approval.as_ref(),
                        );
                        // Recovery can add an obligation even if the file bytes
                        // and proposal still match a local read-back verdict.
                        if control.review.reviewed_signature.as_ref() != Some(&signature)
                            || independent && control.review.outcome.as_ref().is_some_and(|v| !v.independent_reviewed)
                        {
                            control.review.outcome = None;
                        }
                        // Verified local writes and a matching successful verdict
                        // need no review transcript. A rejection still needs the
                        // observed output IDs to detect an unchanged resubmission.
                        let (accepted, review_roles) = if !independent
                            || control.review.outcome.as_ref().is_some_and(|outcome| outcome.passed)
                        {
                            (None, HashSet::new())
                        } else {
                            let store = &self.runner.store;
                            let accepted = if is_root && self.root_followup.is_some() {
                                store.accepted_delivery_before(self.task, node.id, self.chat_start).await?
                            } else { None };
                            let after = if review_saved_work {
                                accepted.as_ref().map_or(0, |message| message.seq)
                            } else { self.chat_start };
                            let roles = store.review_roles(self.task, node.id).await?;
                            tool_output = store.recent_tool_output(self.task, node.id, after).await?;
                            tool_output.extend(store.descendant_review_output(self.task, node.id, after, &roles).await?);
                            (accepted, roles)
                        };
                        let mut text_revision = false;
                        if let Some(previous) = control.review.rejected.as_ref().filter(|_| control.review.outcome.is_none()) {
                            let unchanged = previous.checks == review_verification.checks
                                && previous.user_seq == user_seq
                                && tool_output.iter().all(|output|
                                    previous.tool_output.contains(&crate::util::hash(output)));
                            // A new attachment or new wording alone cannot resolve
                            // a rejection for absent or failed verification.
                            let current_fingerprint = if previous.check_gap {
                                evidence.as_ref().map(|e| e.fingerprint)
                            } else { fingerprint };
                            if previous.fingerprint == current_fingerprint && unchanged {
                                // A changed answer can fix a semantic rejection without new
                                // evidence. Let QA judge once; wording cannot repair a hard check.
                                if previous.check_gap
                                    || control.review.reviewed_text_revision
                                    || previous.summary.trim() == summary.trim()
                                {
                                    let reason = previous.reason.clone();
                                    executor.clear_preview();
                                    control.review.clear_proposal();
                                    executor.inject_intervention(reason.clone());
                                    executor.checkpoint(Some(&control), None).await?;
                                    return Err(OrchestratorError::Incomplete(reason));
                                }
                                text_revision = true;
                            } else {
                                control.review.reviewed_text_revision = false;
                            }
                        }
                        executor.checkpoint(Some(&control), None).await?;
                        if let Some(outcome) = control.review.outcome.clone() {
                            Some(outcome)
                        } else {
                        // Only evidence goes into the review. No code path
                        // schedules commands from the verification contract.
                        let check_results = &control.review.acceptance_checks;
                        let outcome = if !independent {
                            ReviewVerdict::verified_writes()
                        } else {
                        self.check_request_admission()?;
                        if !artifacts.is_empty() {
                            let validated: Vec<_> = artifacts.iter().map(|a| serde_json::json!({
                                "name":a.reference.name,"mime":a.reference.mime,"size_bytes":a.reference.size_bytes,"sha256":a.reference.sha256
                            })).collect();
                            tool_output.push(format!("Runtime-validated attachment bytes for this delivery: {}", serde_json::to_string(&validated).unwrap_or_default()));
                        }
                        let execution_events = self.runner.store.review_events(
                            self.task, self.event_start, node.id, &review_roles,
                        ).await?;
                        let mut binding = self.binding(AgentRole::QualityGate).await?;
                        let selection = self.runner.config.roles.dynamic_models();
                        let mut review_assignment = if selection.is_some() {
                            let plan = self.runner.store.task_model_plan(self.task).await?
                                .ok_or_else(|| RoleError::new("任务缺少质检模型配置"))?;
                            Some(if self.all_roles { plan.assistant } else { plan.quality_gate })
                        } else { None };
                        let routine_passing_review = is_routine_passing_review(
                            self.all_roles,
                            control.review.reasoning_effort.is_some(),
                            selection.is_some_and(|s| s.settings.quality_gate.reasoning_effort.is_some()),
                            control.review.rejected.is_some(),
                            &review_verification,
                            check_results,
                            &review_reasons,
                        );
                        if let Some(effort) = control.review.reasoning_effort.as_ref().filter(|_| !self.all_roles) {
                            if let (Some(selection), Some(role)) = (selection, review_assignment.as_mut()) {
                                role.reasoning_effort = Some(effort.clone());
                                binding.model = selection.models.assigned_model(role, &binding.model.effort).await
                                    .map_err(|e| RoleError::new(e.to_string()))?;
                            } else {
                                binding.model.effort = effort.clone();
                            }
                        } else if routine_passing_review {
                            if let (Some(selection), Some(role)) = (selection, review_assignment.as_ref()) {
                                binding.model.effort = selection
                                    .models
                                    .routine_review_effort(role, &binding.model)
                                    .await;
                            } else {
                                binding.model.effort = crate::llm::models::resolve_routine_review_effort(
                                    None,
                                    &binding.model.effort,
                                );
                            }
                        }
                        if let Some(assignment) = review_assignment.as_mut() {
                            assignment.model_override.clone_from(&binding.model.id);
                            assignment.reasoning_effort = Some(binding.model.effort.clone());
                        }
                        let current_turn = is_root && (self.previous_status == Some(TaskStatus::Succeeded) || answer_status.is_some());
                        let guidance = self.runner.store.review_guidance(
                            self.task, node.id, user_seq,
                            if current_turn { self.chat_start } else { accepted.as_ref().map_or(0,|m|m.seq) },
                        ).await?;
                        // Review the current request, not an already accepted goal.
                        // Private addressed guidance stays inside the addressed role.
                        let assignment = if is_root {
                            self.root_followup.as_ref().map_or(self.goal.text.as_str(), |(original, _)| original.as_str())
                        } else { node.instruction.as_str() };
                        let addressed: Vec<_> = guidance.iter().filter_map(|m|m["content"].as_str()).collect();
                        let information_need = if addressed.is_empty() && !current_turn {
                            assignment.to_owned()
                        } else { addressed.join("\n") };
                        let review_goal = if current_turn {
                            format!("Review only the current public addressed requests below. Earlier accepted work is context, not a new acceptance criterion. Do not require it to be repeated.\nCurrent requests: {}", serde_json::to_string(&guidance).unwrap_or_default())
                        } else {
                            format!("Review actual completion of the assignment, including the current public addressed requests.\nAssigned goal: {assignment}\nPublic addressed guidance: {}", serde_json::to_string(&guidance).unwrap_or_default())
                        };
                        let user_guidance: Vec<_> = guidance
                            .iter()
                            .rev()
                            .filter(|m| m["sender"]["type"] == "user")
                            .filter_map(|m| m["content"].as_str())
                            .collect();
                        let preferred_language = self
                            .runner
                            .store
                            .preferred_user_language(self.task, &user_guidance)
                            .await?;
                        review_reasons.sort();
                        review_reasons.dedup();
                        // Publish the assistant's already-outputted reply (and prepared
                        // attachments) immediately so the user can read the answer and
                        // view/download files while independent verification runs.
                        if is_root {
                            control.review.superseded_replies.retain(|p| p.user_seq == user_seq);
                            let summary_hash = crate::util::hash(&summary);
                            let artifacts_hash = artifacts_signature(&artifacts);
                            let matching_preview = control
                                .review
                                .published_reply
                                .as_ref()
                                .filter(|p| {
                                    p.summary_hash == summary_hash
                                        && p.artifacts_hash == artifacts_hash
                                        && p.user_seq == user_seq
                                });
                            if let Some(preview) = matching_preview {
                                // Stopping clears the live badge. Restore it once on retry,
                                // leaving superseded, rejected and accepted messages alone.
                                if restored_preview.take() == Some(preview.message_id) {
                                    let store = &self.runner.store;
                                    let ids = [preview.message_id];
                                    let messages = store.chat_since(self.task, u64::MAX, &ids).await?;
                                    if messages.first().is_some_and(|m| {
                                        m.kind == ChatKind::Reply
                                            && m.sender == ChatSender::Role(node.id)
                                            && m.review_status.is_none()
                                    }) {
                                        store.set_message_review_status(
                                            self.task, &ids, Some(ChatReviewStatus::Reviewing),
                                        ).await?;
                                    }
                                }
                            } else {
                                let mut supersede_ids: Vec<uuid::Uuid> = control
                                    .review
                                    .superseded_replies
                                    .iter()
                                    .map(|p| p.message_id)
                                    .collect();
                                if let Some(prev) = control.review.published_reply.take() {
                                    if prev.user_seq == user_seq {
                                        supersede_ids.push(prev.message_id);
                                        control.review.superseded_replies.push(prev);
                                    }
                                }
                                let message = self
                                    .runner
                                    .store
                                    .publish_review_preview(
                                        self.task,
                                        node.id,
                                        summary.clone(),
                                        &artifacts,
                                        &supersede_ids,
                                    )
                                    .await?;
                                control.review.published_reply = Some(PublishedReply {
                                    message_id: message.id,
                                    summary_hash,
                                    artifacts_hash,
                                    summary: summary.clone(),
                                    user_seq,
                                });
                                executor.checkpoint(Some(&control), None).await?;
                            }
                        }
                        executor.disarm_preview();
                        let _review_guard = GenerationStatusGuard::new(
                            self.runner.store.clone(),
                            self.task,
                            node.id,
                            "正在独立质检交付内容".into(),
                            None,
                        );
                        node.set_waiting(
                            AgentWaitReason::QualityReview,
                            Some(binding.model.id.clone()),
                        );
                        self.save_node(node).await?;
                        // Initialize the shared QualityGate node under a brief lock, then
                        // release it so parallel delegated subjects can be reviewed
                        // concurrently (QualityGate serializes per subject).
                        let mut quality = {
                            let mut review_role = self.qa_node.lock().await;
                            self.quality_node(&mut review_role).await?
                        };
                        // Use the selected assignment for this call's limits,
                        // but keep the last successful assignment on disk until it responds.
                        if review_assignment.is_some() {
                            quality.model_binding.clone_from(&review_assignment);
                        }
                        let qa = self.reviewer.get_or_init(|| async {
                            let client = binding.client.execution_session()
                                .unwrap_or_else(|| binding.client.clone());
                            let limits = self.model_limits(&quality, &binding.model).await;
                            QualityGate::new(
                                self.runner.scoped_client(self.task, &quality, client, self.allowance.clone(), limits),
                                binding.model.clone(),self.runner.store.clone(),quality.id,
                            ).with_context(self.runner.config.context.clone()).with_limits(limits)
                        }).await;
                        let tokens_used = self.usage.lock().await.tokens_used;
                        let review_tokens_left = self.runner.config.budget.max_tokens
                            .map(|limit| limit.saturating_sub(tokens_used));
                        let mut live_review = previous_review.and_then(|(candidate, session)| {
                            (candidate == signature).then_some(session)
                        });
                        let prior_published: Vec<String> = if is_root {
                            control
                                .review
                                .superseded_replies
                                .iter()
                                .filter(|p| p.user_seq == user_seq && !p.summary.trim().is_empty())
                                .map(|p| p.summary.clone())
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let outcome = self
                            .call(
                                &quality,
                                &binding.model,
                                "独立核对当前交付与实际证据",
                                Some(stop),
                                |step| match step {
                                    crate::qa::ReviewStep::Verdict(v) => &v.reason,
                                    crate::qa::ReviewStep::Check(_) => "调用完成",
                                },
                                async {
                                let (mut verdict, usage) = qa.evaluate_at(
                                    self.task,
                                    crate::qa::AcceptanceEvidence {
                                        subject: Some(node.id),
                                        goal: &review_goal,
                                        dod: &review_verification,
                                        proposal: &summary,
                                        workspace_changes: evidence.as_ref().map(|e| e.paths.as_str()),
                                        tool_output: &tool_output,
                                        events: &execution_events,
                                    },
                                    check_results,
                                    Some(crate::qa::ReviewContext{root_delivery:is_root && evidence.is_some(), model:&binding.model, workspace:&workspace, task_tokens_left:review_tokens_left, information_need:&information_need, review_reasons:&review_reasons, accepted:accepted.as_ref(), preferred_language, prior_published:&prior_published}),
                                    &mut live_review,
                                ).await?;
                                // The same reason also appears in completed role activity.
                                if let crate::qa::ReviewStep::Verdict(outcome) = &mut verdict {
                                    outcome.reason = self.runner.store.redact(&outcome.reason).await;
                                }
                                Ok((verdict, usage))
                                },
                            )
                            .await?;
                        if let Some(assignment) = review_assignment {
                            let mut review_role = self.qa_node.lock().await;
                            if let Some(reviewer) = review_role.as_mut() {
                                if reviewer.model_binding.as_ref() != Some(&assignment) {
                                    reviewer.model_binding = Some(assignment);
                                    self.save_node(reviewer).await?;
                                }
                            }
                        }
                        let outcome = match outcome {
                            crate::qa::ReviewStep::Verdict(outcome) => outcome,
                            crate::qa::ReviewStep::Check(check) => {
                                self.check_budget().await?;
                                executor.track_workspace().await?;
                                let required = review_verification.checks.contains(&check.command);
                                let description = self.runner.store.redact(&format!(
                                    "independent review command {:?}; intent: {}", check.command, check.intent)).await;
                                control.pending_effects.push(PendingEffect { description });
                                executor.checkpoint(Some(&control), None).await?;
                                if self.request_revision(node).await? != user_seq {
                                    control.pending_effects.pop();
                                    if let Some(published) = control.review.published_reply.as_ref() {
                                        self.runner.store.set_message_review_status(self.task, &[published.message_id], None).await?;
                                    }
                                    control.review.clear_proposal();
                                    executor.checkpoint(Some(&control), None).await?;
                                    if node.status == AgentStatus::Waiting {
                                        node.clear_waiting(AgentStatus::Running);
                                        self.save_node(node).await?;
                                    }
                                    continue;
                                }
                                self.check_request_admission()?;
                                let observed = self.wait(Some(stop), async {
                                    Ok(executor.review_run(quality.id, check, required).await?)
                                }).await?;
                                let revision = executor.workspace_evidence().await?.map(|e| e.fingerprint);
                                if self.memory_enabled().await {
                                    let text = serde_json::to_string(&observed.result).expect("serializable check");
                                    self.runner.store.memory_evidence_bounded(self.task, "acceptance_result",
                                        &text, observed.result.truncated).await?;
                                }
                                control.review.record_check(&mut executor, observed.result, revision, user_seq);
                                control.review.operations.require("independent workspace check");
                                control.pending_effects.pop();
                                executor.checkpoint(Some(&control), Some(crate::chat::ExecutionMessage {
                                    message: observed.message, acquisition: None,
                                })).await?;
                                self.emit(quality.id, observed.event.kind, observed.event.intent).await?;
                                self.charge(TokenUsage::default(), 1).await?;
                                pending_review = live_review.map(|session| (signature, session));
                                // Keep the proposal. Review the new result and any
                                // changed workspace or attachment bytes before delivery.
                                continue;
                            }
                        };
                        self.publish_review(quality.id, node.id, &outcome, check_results, &execution_events,
                            evidence.as_ref().map(|changes| changes.paths.as_str())).await?;
                        outcome
                        };
                        control.review.reviewed_text_revision |= text_revision;
                        control.review.outcome = Some(outcome.clone());
                        control.review.reviewed_signature = Some(signature);
                        executor.checkpoint(Some(&control), None).await?;
                        Some(outcome)
                        }
                    };
                    if self.request_revision(node).await? != user_seq {
                        if let Some(published) = control.review.published_reply.as_ref() {
                            self.runner.store.set_message_review_status(self.task, &[published.message_id], None).await?;
                        }
                        control.review.clear_proposal();
                        executor.checkpoint(Some(&control), None).await?;
                        if node.status == AgentStatus::Waiting {
                            node.clear_waiting(AgentStatus::Running);
                            self.save_node(node).await?;
                        }
                        continue;
                    }
                    if node.parent_id.is_none() {
                        *self.last_verification.lock().await = outcome.clone()
                            .map(|verdict| verdict.with_checks(&control.review.acceptance_checks));
                    }
                    if outcome.as_ref().is_none_or(|outcome| outcome.passed) {
                        self.record_midrun_delivery_outcome(node, &mut control, true).await;
                        control.review.proposal = Some((summary.clone(), user_seq));
                        if node.id == self.root {
                            self.process_chat().await?;
                        }
                        if stop.is_cancelled() {
                            if let Some(published) = control.review.published_reply.as_ref() {
                                let _ = self.runner.store.set_message_review_status(self.task, &[published.message_id], None).await;
                            }
                            executor.clear_preview();
                            return Err(OrchestratorError::Cancelled);
                        }
                        if self.request_revision(node).await? != user_seq {
                            if let Some(published) = control.review.published_reply.as_ref() {
                                self.runner.store.set_message_review_status(self.task, &[published.message_id], None).await?;
                            }
                            executor.clear_preview();
                            control.review.clear_proposal();
                            executor.checkpoint(Some(&control), None).await?;
                            if node.status == AgentStatus::Waiting {
                                node.clear_waiting(AgentStatus::Running);
                                self.save_node(node).await?;
                            }
                            continue;
                        }
                        let summary_hash = crate::util::hash(&summary);
                        let artifacts_hash = artifacts_signature(&artifacts);
                        let published_message = control
                            .review
                            .published_reply
                            .as_ref()
                            .filter(|p| {
                                p.user_seq == user_seq
                                    && p.summary_hash == summary_hash
                                    && p.artifacts_hash == artifacts_hash
                            })
                            .map(|p| p.message_id);
                        let supersede_ids: Vec<uuid::Uuid> = control
                            .review
                            .superseded_replies
                            .iter()
                            .filter(|p| p.user_seq == user_seq)
                            .map(|p| p.message_id)
                            .collect();
                        let mut integrated_worktree: Option<crate::worktree::IntegrationOutcome> = None;
                        if let (Some(wt), Some(mut revision)) = (reviewed_tree, approval) {
                            let subject = executor
                                .commit_message()
                                .map(str::trim)
                                .filter(|m| !m.is_empty())
                                .or_else(|| {
                                    title
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|t| !t.is_empty())
                                })
                                .unwrap_or(&self.goal.text);
                            match crate::worktree::integrate_reviewed_worktree(
                                &self.runner.store,
                                wt,
                                subject,
                                &mut revision,
                            )
                            .await
                            {
                                outcome @ (crate::worktree::IntegrationOutcome::NoChanges
                                | crate::worktree::IntegrationOutcome::AlreadyApplied
                                | crate::worktree::IntegrationOutcome::Integrated { .. }) => {
                                    integrated_worktree = Some(outcome);
                                }
                                crate::worktree::IntegrationOutcome::RebaseConflict {
                                    target_branch,
                                    main_head,
                                    conflicting_files,
                                    detail,
                                } => {
                                    let branch_desc = target_branch
                                        .as_deref()
                                        .unwrap_or("HEAD");
                                    let files_desc = conflicting_files.join(", ");
                                    let reason = format!(
                                        "自动线性合入主线失败（rebase 冲突）：主分支 `{branch_desc}` 已推进至 {}，冲突文件：{files_desc}。已自动中止 rebase，主工作区未被修改，你的临时工作区保持完整。请在当前 worktree 中基于最新主线（`git rebase {}`）解决冲突、重新验证后再提交完成。\n详情：{detail}",
                                        &main_head[..main_head.len().min(7)],
                                        &main_head[..main_head.len().min(7)],
                                    );
                                    if let Some(published) = control.review.published_reply.as_ref() {
                                        let _ = self.runner.store.set_message_review_status(self.task, &[published.message_id], None).await;
                                    }
                                    executor.clear_preview();
                                    control.review.clear_proposal();
                                    executor.inject_intervention(reason);
                                    executor.checkpoint(Some(&control), None).await?;
                                    if node.status == AgentStatus::Waiting {
                                        node.clear_waiting(AgentStatus::Running);
                                        self.save_node(node).await?;
                                    }
                                    continue;
                                }
                                crate::worktree::IntegrationOutcome::CheckoutBlocked {
                                    files,
                                    detail,
                                    retry,
                                    ..
                                } => {
                                    self.runner.store.store_artifact_blobs(&artifacts).await?;
                                    let pending = crate::worktree::PendingWorktreeIntegration {
                                        approval: revision,
                                        subject: subject.to_owned(),
                                        requires_user: retry.requires_user(),
                                        signing_required: retry == crate::worktree::IntegrationRetry::SigningRequired,
                                        files,
                                        detail: detail.clone(),
                                        user_seq,
                                        role_id: node.id,
                                        summary: summary.clone(),
                                        artifacts: artifacts
                                            .iter()
                                            .map(|a| a.reference.clone())
                                            .collect(),
                                        published_message,
                                        supersede_ids: supersede_ids.clone(),
                                        queued_at: chrono::Utc::now(),
                                    };
                                    if let Some(published) = control.review.published_reply.as_ref() {
                                        let _ = self
                                            .runner
                                            .store
                                            .set_message_review_status(
                                                self.task,
                                                &[published.message_id],
                                                None,
                                            )
                                            .await;
                                    }
                                    self.runner
                                        .store
                                        .mark_worktree_pending_integration(self.task, &pending)
                                        .await?;
                                    executor.clear_preview();
                                    control.review.clear_proposal();
                                    executor.checkpoint(Some(&control), None).await?;
                                    return Err(if pending.requires_user {
                                        OrchestratorError::Blocked(detail)
                                    } else {
                                        OrchestratorError::AwaitingWorktreeIntegration(detail)
                                    });
                                }
                            }
                        }
                        if node.parent_id.is_some()
                            || self.runner.store.finish_reviewed_chat(
                                self.task, user_seq, node.id, &summary, answer_status, &artifacts,
                                published_message, &supersede_ids,
                            ).await?
                        {
                            if node.parent_id.is_none() && self.active_worktree.is_some() {
                                if let Some(outcome) = integrated_worktree {
                                    deferred_worktree_cleanup = Some(Some(outcome));
                                } else if answer_status == Some(TaskStatus::Succeeded) {
                                    deferred_worktree_cleanup = Some(None);
                                }
                            }
                            control.review.superseded_replies.clear();
                            executor.clear_preview();
                            let passed_branch_checks = if node.parent_id.is_some() {
                                // Only repeat the parent's own checks and the
                                // verified exit codes, not model claims or logs.
                                let mut checks = Vec::new();
                                for check in &control.review.acceptance_checks {
                                    if check.exit_code == 0 && control.review.dod.checks.contains(&check.command)
                                        && !checks.contains(&check.command)
                                    {
                                        checks.push(check.command.clone());
                                    }
                                }
                                checks
                            } else { Vec::new() };
                            return Ok(ReviewedCompletion {
                                summary, revision: user_seq, preserved_status: answer_status, passed_branch_checks,
                            });
                        }
                        if let Some(published) = control.review.published_reply.as_ref() {
                            self.runner.store.set_message_review_status(self.task, &[published.message_id], None).await?;
                        }
                        executor.clear_preview();
                        control.review.clear_proposal();
                        executor.checkpoint(Some(&control), None).await?;
                        if node.status == AgentStatus::Waiting {
                            node.clear_waiting(AgentStatus::Running);
                            self.save_node(node).await?;
                        }
                        continue;
                    }
                    let outcome = outcome.unwrap();
                    let exhausted = self.runner.config.max_revisions
                        .is_some_and(|max| control.review.revisions >= max);
                    if !exhausted { control.review.revisions += 1; }
                    let published_to_user = if is_root {
                        control.review.published_reply.take().filter(|p| p.user_seq == user_seq)
                    } else {
                        None
                    };
                    let correction = if let Some(published) = published_to_user {
                        self.runner
                            .store
                            .set_message_review_status(
                                self.task,
                                &[published.message_id],
                                Some(polaris_core::ChatReviewStatus::NeedsRevision),
                            )
                            .await?;
                        control.review.superseded_replies.push(published);
                        format!(
                            "Review found a material defect: {}\n\
                             Use existing evidence first. If verification is needed, choose the smallest safe check. \
                             Never repeat side effects to satisfy a check.\n\
                             IMPORTANT: Your previous reply (and any delivered files) has ALREADY been shown to the user in the chat thread. \
                             Do NOT repeat or rewrite the full previous message. After fixing the issue, write a concise follow-up correction \
                             in the user's language briefly explaining what was wrong in the previous message/files and what you fixed \
                             (and noting that unchanged parts still stand). If any delivered file changed, use `deliver` with ONLY the updated file(s); \
                             if no delivered file changed, finish without re-attaching unchanged files.",
                            outcome.reason
                        )
                    } else {
                        format!("Review found a material defect: {}\nUse existing evidence first. If verification is needed, choose the smallest safe check. Never repeat side effects to satisfy a check. Preserve every correct, relevant part of the previous proposed delivery. Make the smallest necessary correction, and return the complete revised delivery, not merely the correction. Previous proposed delivery (data): {}", outcome.reason, serde_json::to_string(&summary).unwrap_or_default())
                    };
                    let check_gap = outcome.has_check_gap(&control.review.acceptance_checks);
                    control.review.rejected = Some(RejectedDelivery {
                        summary,
                        fingerprint: if check_gap { evidence.as_ref().map(|e| e.fingerprint) } else { fingerprint },
                        check_gap,
                        checks: review_verification.checks.clone(),
                        tool_output: tool_output.iter().map(|text| crate::util::hash(text)).collect(),
                        reason: outcome.reason.clone(),
                        user_seq,
                    });
                    control.review.clear_proposal();
                    executor.inject_intervention(correction);
                    executor.checkpoint(Some(&control), None).await?;
                    self.runner.store.put_decision(&Decision {
                        id: DecisionId::new(), task_id: self.task, agent_id: node.id,
                        applies_at: self.runner.store.last_event_seq(self.task).await?,
                        deviation: DeviationLevel::Moderate, level: InterventionLevel::Correct,
                        rationale: outcome.reason.clone(), instruction: None, confidence: 1.0,
                    }).await?;
                    if exhausted {
                        return Err(OrchestratorError::Incomplete(outcome.reason));
                    }
                    if node.status == AgentStatus::Waiting {
                        node.clear_waiting(AgentStatus::Running);
                        self.save_node(node).await?;
                    }
                    self.record_midrun_delivery_outcome(node, &mut control, false).await;
                    let notice = self.runner.store.redact(&outcome.reason).await;
                    self.runner.store.generation_progress(
                        self.task,
                        node.id,
                        "验收未通过，正在修订".into(),
                        String::new(),
                        (!notice.trim().is_empty()).then_some(notice),
                    );
                } else if !executor.has_pending_intervention() {
                    self.maybe_run_midrun_audit(
                        node,
                        &mut executor,
                        &mut control,
                        stop,
                        user_seq,
                    )
                    .await?;
                }
            }
        }.await;
        let stop_reason = match &result {
            Ok(_) => "completed",
            Err(OrchestratorError::PausedForUpdate) => "paused_for_update",
            Err(OrchestratorError::Cancelled) => "cancelled",
            Err(OrchestratorError::BudgetExhausted) => "budget_exhausted",
            Err(OrchestratorError::Blocked(_)) => "blocked",
            Err(OrchestratorError::AwaitingWorktreeIntegration(_)) => "awaiting_worktree_integration",
            Err(OrchestratorError::Incomplete(_)) => "incomplete",
            Err(_) => "failed",
        };
        crate::state_awareness::save_on_stop(
            &self.runner.store,
            self.task,
            node.id,
            &workspace,
            stop_reason,
            &executor,
        )
        .await;
        if let (Some(wt), Some(cleanup)) = (self.active_worktree.as_ref(), deferred_worktree_cleanup) {
            match cleanup {
                Some(outcome) => {
                    crate::worktree::finalize_integrated_worktree(
                        &self.runner.store,
                        wt,
                        &outcome,
                    )
                    .await;
                }
                None => {
                    crate::worktree::cleanup_if_unchanged(&self.runner.store, wt).await;
                }
            }
        }
        result
    }
    async fn delegate_with_chat(
        self: &Arc<Self>,
        parent: &AgentNode,
        workspace: &std::path::Path,
        tasks: Delegation,
        executor: &mut Executor,
        started_at_user_seq: u64,
        control: &mut ExecutionControl,
    ) -> Result<DelegationResult> {
        let (notice_tx, notices) = tokio::sync::mpsc::unbounded_channel();
        // Honor the choice we advertised when this role began, even if
        // the model inventory ages out while it plans the assignment.
        let delegation = self.delegate(parent, executor.model().effort.clone(), workspace, tasks,
            executor.economy_worker(), Some(notice_tx));
        self.wait_with_chat(parent, executor, started_at_user_seq, control, delegation, notices).await
    }

    /// Waiting for a dependency never creates a second execution loop.
    /// Both ordinary delegation and independent child tasks use this scheduler.
    async fn wait_with_chat<T, F: Future<Output = Result<T>>>(
        self: &Arc<Self>,
        parent: &AgentNode,
        executor: &mut Executor,
        started_at_user_seq: u64,
        control: &mut ExecutionControl,
        work: F,
        mut notices: tokio::sync::mpsc::UnboundedReceiver<WaitingTrigger>,
    ) -> Result<T> {
        let mut ready = self.runner.store.chat_ready.subscribe();
        tokio::pin!(work);
        let mut handled_through = started_at_user_seq;
        let idle = Duration::from_secs(self.runner.store.tuning().child_idle_secs.into());
        loop {
            if self.is_updating() {
                return work.await;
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
                result = &mut work => return result,
                message = pending => WaitingTrigger::Addressed(Box::new(message?)),
                Some(notice) = notices.recv() => notice,
                quiet = self.runner.active_roles.stalled_children(parent.id, idle) => WaitingTrigger::ChildQuiet(quiet),
            };
            if let WaitingTrigger::Addressed(message) = &trigger {
                handled_through = handled_through.max(message.seq);
            }
            let reply = self.work_during_delegation(parent, executor, &trigger, control);
            tokio::pin!(reply);
            tokio::select! {
                result = &mut work => {
                    let result = result?;
                    match reply.await {
                        Ok(()) | Err(OrchestratorError::PausedForUpdate) => return Ok(result),
                        Err(error) => return Err(error),
                    }
                }
                result = &mut reply => match result {
                    Ok(()) => {}
                    Err(OrchestratorError::PausedForUpdate) => return work.await,
                    Err(error) => return Err(error),
                },
            }
        }
    }

    async fn wait_owned_task(
        self: &Arc<Self>, parent: &AgentNode, executor: &mut Executor,
        user_seq: u64, control: &mut ExecutionControl, task: TaskId, waiting: bool,
    ) -> Result<TaskStatus> {
        let stop = self.runner.active_roles.token(parent.id).expect("waiting owner is active");
        let mut updates = self.runner.store.subscribe_updates();
        let mut updating = self.runner.updating.clone();
        let work = async {
            loop {
                self.check_request_admission()?;
                self.check_budget().await?;
                if stop.is_cancelled() { return Err(OrchestratorError::Cancelled); }
                let (row, _) = self.runner.store.get_task(task).await?;
                if !matches!(row.status, TaskStatus::Pending | TaskStatus::Running) {
                    return Ok(row.status);
                }
                let deadline = self.wall_clock_deadline();
                let budget_timer = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => return Err(OrchestratorError::Cancelled),
                    Ok(_) = updating.wait_for(|u| *u) => return Err(OrchestratorError::PausedForUpdate),
                    _ = budget_timer => {}
                    // A preview does not change the child's status or budget.
                    _ = async {
                        while let Ok(crate::store::TaskUpdate::Generation { .. }) = updates.recv().await {}
                    } => {}
                }
            }
        };
        let mut owner = parent.clone();
        if !waiting {
            let target = self.owned_task_wait_target(task).await;
            owner.set_waiting(AgentWaitReason::OwnedTask, Some(target));
            self.save_node(&owner).await?;
        }
        let (_notice_tx, notices) = tokio::sync::mpsc::unbounded_channel();
        let result = Box::pin(self.wait_with_chat(&owner, executor, user_seq, control, work, notices)).await?;
        if !waiting {
            owner.clear_waiting(AgentStatus::Running);
            self.save_node(&owner).await?;
        }
        Ok(result)
    }

    async fn owned_task_wait_target(&self, task: TaskId) -> String {
        let title = self.runner.store.task_title(task).await.ok().flatten();
        let goal = if title.as_deref().map(str::trim).is_some_and(|t| !t.is_empty()) {
            None
        } else if let Ok((state, _)) = self.runner.store.get_task(task).await {
            self.runner.store.get_goal(state.goal_id).await.ok().map(|g| g.text)
        } else {
            None
        };
        format_owned_task_target(title.as_deref(), goal.as_deref(), task)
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
                executor.clear_preview();
                let reason = crate::util::scrub(&error.to_string());
                self.role_event(parent, executor.model(), RoleStatus::Failed,
                    reason.clone(), error.usage).await?;
                if let WaitingTrigger::Addressed(message) = trigger {
                    self.runner.store.finish_delivery(message.id, parent.id, Some(&reason)).await?;
                }
                executor.begin_waiting_request(serde_json::json!({
                    "type":"waiting_request_failed","reason":reason,
                    "uncertain_actions":control.interrupted_effects(),
                    "instruction":"Continue the delegated work; verify any partial actions before repeating them."
                }), None);
                control.pending_effects.truncate(depth);
                executor.checkpoint(Some(control), None).await?;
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
        use crate::executor::{ExecutorStep, WaitingAction, WaitingRequest};
        let stop = self.runner.active_roles.token(parent.id).expect("waiting parent is active");
        if parent.id == self.root {
            let mut root_node = parent.clone();
            let artifact_staging = self.runner.store.artifact_staging(self.task, self.round.id);
            self.apply_armed_model_switch(&mut root_node, None, executor, &artifact_staging)
                .await?;
        }
        let model = executor.model().clone();
        let nodes = self.runner.store.agents(self.task).await?;
        let children: Vec<_> = nodes.iter().filter(|node| node.parent_id == Some(parent.id)).collect();
        let decisions = self.runner.store.list_decisions(self.task).await?;
        let statuses: Vec<_> = children.iter().map(|child| {
            let last_check = decisions.iter().rev()
                .find(|decision| decision.agent_id == child.id && decision.applies_at > self.event_start)
                .map(|decision| decision.rationale.as_str());
            serde_json::json!({
                "id": child.id, "title": child.title, "status": child.status,
                "latest_rejection": last_check,
                "result": child.result,
            })
        }).collect();
        let priority_user_texts = match trigger {
            WaitingTrigger::Addressed(message)
                if matches!(message.sender, polaris_core::ChatSender::User) =>
            {
                vec![message.content.as_str()]
            }
            _ => Vec::new(),
        };
        let preferred_language = self
            .runner
            .store
            .preferred_user_language(self.task, &priority_user_texts)
            .await?;
        let (mut context, label, need) = match trigger {
            WaitingTrigger::Addressed(message) => (serde_json::json!({
                "type": "reply_during_delegation",
                "user_message": { "id": message.id, "sender": message.sender, "kind": message.kind },
                "children": statuses,
                "instruction": "Handle the addressed message with this ID using ordinary actions, then send a linked reply. A role handoff stays within the existing assignment. Do not end the parent task while children are running."
            }), "委派期间处理定向请求", Some(message.content.as_str())),
            WaitingTrigger::ChildFailed { id, title, result } => (serde_json::json!({
                "type": "supervise_during_delegation",
                "failed_child": {"id":id,"title":title,"result":result},
                "children": statuses,
                "instruction": "A direct child failed while siblings are still working. Inspect evidence, repair or reassign only if useful, and preserve independent work. Record only the supervision decision, not a delivery. Use blocked_reason for a blocker needing user action."
            }), "委派期间处理子任务失败", None),
            WaitingTrigger::ChildQuiet(quiet) => (serde_json::json!({
                "type":"supervise_during_delegation",
                "quiet_children":quiet.iter().map(|(id, seconds)| serde_json::json!({"id":id,"quiet_seconds":seconds})).collect::<Vec<_>>(),
                "children":statuses,
                "instruction":"Each listed child has had no execution activity for quiet_seconds. Check whether a handoff or intervention is useful. A quiet period alone does not establish failure. Record only the supervision decision, not a delivery. Use blocked_reason for a blocker needing user action. Let work continue without polling."
            }), "委派期间检查静默子任务", None),
        };
        if let Some(lang) = preferred_language {
            context["preferred_language"] = lang.into();
        }
        let request = match trigger {
            WaitingTrigger::Addressed(_) => WaitingRequest::Addressed,
            WaitingTrigger::ChildFailed { .. } | WaitingTrigger::ChildQuiet(_) => WaitingRequest::Supervision,
        };
        executor.begin_waiting_request(context, need);
        if let WaitingTrigger::Addressed(message) = trigger {
            if matches!(message.sender, polaris_core::ChatSender::User) {
                executor.observe_request(message.seq).await;
                executor.process_user_safety_messages(message.seq).await;
            }
            if message.private || !matches!(message.sender, polaris_core::ChatSender::User) {
                executor.restrict_addressed_review();
            }
        }
        let conversations = crate::conversations::ConversationAccess {
            store: &self.runner.store, current: self.task, agent: parent.id,
            dispatch: self.runner.chat_dispatch.as_deref(),
        };
        let mut verified_native = false;
        let mut independent = true;
        loop {
            self.check_budget().await?;
            self.check_request_admission()?;
            self.role_event(parent, &model, RoleStatus::Running, label.into(), TokenUsage::default()).await?;
            let decision = self.wait_model(Some(&stop), async {
                executor.task_tokens_left=self.runner.config.budget.max_tokens;
                if let Some(left)=&mut executor.task_tokens_left { *left=left.saturating_sub(self.usage.lock().await.tokens_used); }
                executor.decide_during_delegation(request).await.map_err(OrchestratorError::Role)
            }).await;
            let (action, usage) = match decision {
                Ok(result) => result,
                Err(error) => {
                    if let OrchestratorError::Role(role) = &error {
                        // The waiting controller publishes this failure once, with its usage.
                        self.charge(role.usage, 1).await?;
                    } else {
                        self.charge_interrupted(parent, &model, executor.take_usage(), 1, &error).await?;
                    }
                    return Err(error);
                }
            };
            let reply = match action {
                WaitingAction::Reply(reply) => Some(reply),
                WaitingAction::Plan(plan) => {
                    match plan.steps.as_slice() {
                        [ExecutorStep::Done { summary, .. } | ExecutorStep::Reply { summary }] => {
                            // Closing a watchdog event is not a submission for the
                            // parent. Real operations keep their own obligations.
                            if request == WaitingRequest::Addressed {
                                control.review.apply_review_preferences(plan.review_criteria, plan.review_reasoning_effort);
                            }
                            Some(crate::chat::ChatReply::completed(summary.clone()))
                        }
                        [ExecutorStep::Deliver { .. }] => {
                            executor.clear_preview();
                            executor.begin_waiting_request(serde_json::json!({
                                "instruction":"Do not close the parent or claim file delivery while delegation is active. Finish the current addressed request with a linked reply; deliver files at the final root boundary."
                            }), need);
                            None
                        }
                        [ExecutorStep::Blocked { reason }] => Some(crate::chat::ChatReply::blocked(reason.clone())),
                        _ => {
                            use crate::conversations::ConversationAction;
                            let native = matches!(plan.steps.as_slice(), [ExecutorStep::Conversation {
                                action: ConversationAction::UpdateTodo { .. }
                                    | ConversationAction::RecordTodo { .. }
                                    | ConversationAction::AutonomousPublishItem { .. }
                                    | ConversationAction::AutonomousUpdateSettings { .. }
                                    | ConversationAction::AutonomousSetWorkspacePolicy { .. }
                                    | ConversationAction::AutonomousSetLongTermTask { .. }
                                    | ConversationAction::AutonomousResolveItem { .. }, .. }]);
                            let read_only = plan.steps.iter().all(|step| matches!(step,
                                ExecutorStep::Read { .. } | ExecutorStep::Inspect { .. } |
                                ExecutorStep::Recall { .. } | ExecutorStep::Report { .. } |
                                ExecutorStep::SendUpdate { .. } |
                                ExecutorStep::ListModels { .. } | ExecutorStep::Conversation {
                                    action: ConversationAction::GetTodo { .. } | ConversationAction::Read { .. } |
                                        ConversationAction::LocateMessages { .. } | ConversationAction::Search { .. } |
                                        ConversationAction::OwnedTasks | ConversationAction::FindActivity { .. } |
                                        ConversationAction::AutonomousProbeWorkspace { .. }, .. }));
                            let user_seq = self.request_revision(parent).await?;
                            Box::pin(self.execute_plan(parent, executor, plan, control, &conversations,
                                &stop, user_seq, usage, true)).await?;
                            if native {
                                let verified = executor.verified_native_mutation();
                                verified_native |= verified;
                                independent &= verified;
                            } else {
                                independent &= read_only;
                            }
                            continue;
                        }
                    }
                }
            };
            self.charge(usage, 1).await?;
            self.role_event(parent, &model, RoleStatus::Completed, "委派期间执行步骤".into(), usage).await?;
            if let Some(reply) = reply {
                let active: Vec<_> = self.runner.store.agents(self.task).await?
                    .into_iter().filter(|node| node.parent_id == Some(parent.id) || Some(node.id) == parent.parent_id)
                    .collect();
                match trigger {
                    WaitingTrigger::Addressed(message) => {
                        crate::chat::acknowledge_execution_request(
                            &self.runner.store, message, parent, &active, reply,
                            independent && verified_native,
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
                executor.clear_preview();
                executor.begin_waiting_request(serde_json::json!({
                    "type":"waiting_request_handled",
                    "instruction":"This addressed request or supervision event is handled. Resume the original delegation and continue the parent task when the batch completes."
                }), None);
                executor.checkpoint(Some(control), None).await?;
                return Ok(());
            }
        }
    }

    async fn publish_review(
        &self,
        reviewer: AgentId,
        subject: AgentId,
        outcome: &ReviewVerdict,
        check_results: &[CheckResult],
        events: &[Event],
        paths: Option<&str>,
    ) -> Result<()> {
        if !outcome.independent_reviewed {
            return Ok(());
        }
        let store = &self.runner.store;
        // A crash can leave a durable QA verdict but no executor checkpoint.
        // Use the final model turn, not usage or verdict text: two genuine
        // reviews may be identical. Keep this private key out of telemetry.
        let turn = store.context_state_text_field(
            self.task, reviewer, &format!("review:{subject}"), "$.last_turn[1]",
        ).await?;
        let stream = format!("published-review:{subject}");
        if let Some(turn) = turn {
            if let Some((previous, after)) = store.context_state::<(String, EventSeq)>(
                self.task, reviewer, &stream,
            ).await? {
                if previous == turn && store.events_after(self.task, after).await?.iter().any(|event| {
                    event.agent_id == Some(reviewer)
                        && matches!(event.kind, EventKind::QualityReview { subject: id, .. } if id == subject)
                }) {
                    return Ok(());
                }
            }
            // Persist the lower bound first so a restart on either side of
            // append_event can distinguish a missing event from a replay.
            let after = store.last_event_seq(self.task).await?;
            store.put_context_state(self.task, reviewer, &stream, &(turn, after)).await?;
        }
        let secrets = store.cached_secrets().await;
        let redact = |s: &str| crate::secrets::redact_with_secrets(s, secrets.as_deref());
        let checks = check_results.iter().map(|check| {
            format!("{}（退出码：{}）", redact(&check.command), check.exit_code)
        }).collect();
        let evidence = summarize_review_evidence(events, paths, redact);
        self.emit(reviewer, EventKind::QualityReview {
            subject,
            passed: outcome.passed,
            reason: outcome.reason.clone(),
            criteria: outcome.criteria.iter().map(|s| redact(s)).collect(),
            checks,
            evidence,
        }, None).await?;
        if let Ok(node) = store.agent(self.task, subject).await {
            let model_id = node
                .model_binding
                .as_ref()
                .map(|b| b.model_override.clone())
                .filter(|m| !m.is_empty());
            if let Some(model_id) = model_id {
                let connection_id = node
                    .model_binding
                    .as_ref()
                    .map(|b| b.profile_id.clone())
                    .unwrap_or_default();
                let transport = match store.latest_agent_transport(self.task, subject).await {
                    Some(transport) => transport,
                    None => {
                        let is_agent = store
                            .context_state_text_field(
                                self.task,
                                subject,
                                "executor",
                                "$.bound_model.is_agent",
                            )
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|v| v == "true" || v == "1");
                        if is_agent {
                            polaris_core::ExecutionTransport::Agent
                        } else {
                            polaris_core::ExecutionTransport::Functions
                        }
                    }
                };
                let profile = store.resolve_prompt_profile_for(&model_id, None);
                store
                    .record_behavior_event(crate::calibration::BehaviorEventInput {
                        task_id: self.task,
                        workspace: String::new(),
                        agent_id: Some(subject),
                        role: node.role,
                        connection_id,
                        model: model_id,
                        transport,
                        profile,
                        kind: if outcome.passed {
                            crate::calibration::BehaviorEventKind::QaPass
                        } else {
                            crate::calibration::BehaviorEventKind::QaRework
                        },
                        detail: None,
                    })
                    .await;
            }
        }
        Ok(())
    }

    async fn record_operation_result(&self, executor: &mut Executor, control: &mut ExecutionControl, user_seq: u64) -> Result<()> {
        if let Some(receipt) = executor.take_write_receipt() {
            control.review.operations.record_write(receipt, self.round.document_edit_bytes);
        } else if executor.last_step_is_write() {
            control.review.operations.require("write attempt without verified receipt");
        }
        if let Some(result) = executor.take_check_result().filter(|result|
            control.review.dod.checks.contains(&result.command)
                || control.review.requested.checks.contains(&result.command))
        {
            let evidence = executor.workspace_evidence().await?;
            executor.note_accepted_check(result.exit_code);
            control.review.record_check(executor, result, evidence.as_ref().map(|e| e.fingerprint), user_seq);
        }
        Ok(())
    }

    /// Execute a bounded plan without asking the model to choose already-known
    /// operations again. Each operation still has its own durable receipt.
    #[allow(clippy::too_many_arguments)]
    async fn execute_plan(
        self: &Arc<Self>,
        node: &AgentNode,
        executor: &mut Executor,
        plan: crate::executor::OperationPlan,
        control: &mut ExecutionControl,
        conversations: &crate::conversations::ConversationAccess<'_>,
        stop: &CancellationToken,
        user_seq: u64,
        mut usage: TokenUsage,
        waiting: bool,
    ) -> Result<Option<String>> {
        let lookup = plan.is_lookup();
        let effort = match node.role {
            AgentRole::Assistant | AgentRole::TechDirector => plan.review_reasoning_effort,
            _ => None,
        };
        control.review.apply_review_preferences(plan.review_criteria, effort);
        use crate::executor::ExecutorStep;
        let deferrable_for_user_message = !waiting
            && node.id == self.root
            && !plan.steps.is_empty()
            && plan.steps.iter().all(|step| {
                !matches!(
                    step,
                    ExecutorStep::Done { .. }
                        | ExecutorStep::Deliver { .. }
                        | ExecutorStep::Reply { .. }
                        | ExecutorStep::Blocked { .. }
                        | ExecutorStep::SendUpdate { .. }
                )
            });
        if deferrable_for_user_message
            && self
                .runner
                .store
                .has_unseen_user_message_after(self.task, node.id, user_seq)
                .await?
        {
            if let Err(error) = executor.settle_pending_stream().await {
                usage.add(executor.take_usage());
                self.charge(usage, 0).await?;
                let model = executor.model().clone();
                self.role_event(
                    node,
                    &model,
                    RoleStatus::Failed,
                    crate::util::scrub(&error.to_string()),
                    usage,
                )
                .await?;
                return Err(RoleError::new(error.to_string()).into());
            }
            usage.add(executor.take_usage());
            if usage.total() > 0 {
                self.charge(usage, 0).await?;
            }
            executor.clear_preview();
            executor.defer_unexecuted_plan(
                "Skipped before execution because a new user message arrived while you were deciding. Prioritize replying to the user's latest message promptly (with a concise initial answer or estimate if verification is still needed) before resuming or retrying other work."
                    .into(),
            );
            executor.checkpoint(Some(control), None).await?;
            return Ok(None);
        }
        if let Some(commentary) = plan.assistant_text.filter(|text| !text.trim().is_empty()) {
            let recipients = node.parent_id.into_iter().collect();
            self.runner
                .store
                .role_message(self.task, node.id, recipients, ChatKind::Reply, commentary, None)
                .await?;
        }
        let count = plan.steps.len();
        let can_mutate = |step: &ExecutorStep| matches!(step,
            ExecutorStep::Edit { .. } | ExecutorStep::Replace { .. } | ExecutorStep::Run { .. });
        let last_effect = plan.steps.iter().rposition(can_mutate);
        let mut read_recall = None;
        for (index, step) in plan.steps.into_iter().enumerate() {
            if index > 0 {
                self.check_budget().await?;
                self.check_request_admission()?;
                if self.request_revision(node).await? != user_seq {
                    let notice = if node.id == self.root {
                        "New user message arrived; the unexecuted batch suffix was discarded. Prioritize replying to the user's latest message promptly (with a concise initial answer or estimate if verification is still needed) before continuing other work."
                    } else {
                        "New addressed guidance arrived; the unexecuted batch suffix was discarded. Reassess using actual receipts."
                    };
                    executor.inject_intervention(notice.into());
                    executor.checkpoint(Some(control), None).await?;
                    return Ok(None);
                }
            }
            if can_mutate(&step) {
                if let Some(focus) = read_recall.take() {
                    executor.reconsider_batch_suffix(focus);
                    executor.checkpoint(Some(control), None).await?;
                    return Ok(None);
                }
            }
            let is_read = matches!(&step, ExecutorStep::Read { .. });
            let read_plan = lookup.then_some(crate::executor::ReadPlan { index, requested: count });
            let (completion, failed) = self.execute_operation(
                node, executor, step, read_plan, control, conversations, stop, user_seq,
                std::mem::take(&mut usage), waiting,
            ).await?;
            if completion.is_some() { return Ok(completion); }
            if failed {
                if index + 1 < count {
                    executor.inject_intervention("A batch operation failed; the remaining operations were not executed. Inspect the receipt before deciding what to do.".into());
                    executor.checkpoint(Some(control), None).await?;
                }
                return Ok(None);
            }
            if !waiting && is_read && last_effect.is_some_and(|last| last > index) {
                if let Some(memory) = &self.runner.memory {
                    if let Some(focus) = executor.preview_batch_read(memory, self.task, node.id).await {
                        read_recall = Some(focus);
                    }
                }
            }
        }
        if !waiting
            && node.id == self.root
            && self
                .runner
                .store
                .has_unseen_user_message_after(self.task, node.id, user_seq)
                .await?
        {
            executor.inject_intervention(
                "New user message arrived while the previous operation was running. Prioritize replying to the user's latest message promptly (with a concise initial answer or estimate if verification is still needed) before continuing other work."
                    .into(),
            );
            executor.checkpoint(Some(control), None).await?;
        }
        Ok(None)
    }

    // An interrupted action may already have a billed decision or repair
    // attempt. Settle only reported usage and leave the task outcome to the
    // original cancellation, budget or update error.
    async fn charge_interrupted(
        &self, node: &AgentNode, model: &ModelId, usage: TokenUsage, steps: u64,
        error: &OrchestratorError,
    ) -> Result<()> {
        self.charge(usage, steps).await?;
        if usage.input_tokens > 0 || usage.output_tokens > 0 {
            self.role_event(node, model, RoleStatus::Failed,
                crate::util::scrub(&error.to_string()), usage).await?;
        }
        Ok(())
    }

    /// One operation boundary for both active and waiting controllers. The
    /// scheduler decides what request is active; it does not reimplement tools.
    #[allow(clippy::too_many_arguments)]
    async fn execute_operation(
        self: &Arc<Self>,
        node: &AgentNode,
        executor: &mut Executor,
        step: crate::executor::ExecutorStep,
        read_plan: Option<crate::executor::ReadPlan>,
        control: &mut ExecutionControl,
        conversations: &crate::conversations::ConversationAccess<'_>,
        stop: &CancellationToken,
        user_seq: u64,
        mut usage: TokenUsage,
        waiting: bool,
    ) -> Result<(Option<String>, bool)> {
        use crate::executor::ExecutorStep;
        let depth = control.pending_effects.len();
        // Waiting on a child can run additional decisions, even on a newly
        // selected model. Keep this decision separate from those requests.
        let model = executor.model().clone();
        let profile = executor.decision_profile();
        usage.add(executor.take_usage());
        let ready = if stop.is_cancelled() {
            Err(OrchestratorError::Cancelled)
        } else {
            control.review.begin_operation(&step);
            match &step {
                ExecutorStep::ListModels { .. } => self.wait_model(Some(stop), self.delegation_models()).await
                    .map(|models| executor.set_delegation_models(models)),
                // Invalid ownership is returned as a normal tool error. Never
                // wait for another role's task or create a cyclic wait.
                ExecutorStep::Conversation { action: crate::conversations::ConversationAction::AwaitTask { task_id }, .. }
                    if conversations.require_owned(*task_id).await.is_ok() =>
                        Box::pin(self.wait_owned_task(node, executor, user_seq, control, *task_id, waiting)).await.map(|_| ()),
                _ => Ok(()),
            }
        };
        if let Err(error) = ready {
            if usage.input_tokens > 0 || usage.output_tokens > 0 {
                // Consume the accepted decision before publishing its usage.
                // No pending-effect checkpoint has been written yet.
                executor.checkpoint(None::<&()>, None).await?;
            }
            self.charge_interrupted(node, &model, usage, 0, &error).await?;
            return Err(error);
        }
        if let Some(effect) = pending_effect(&step) {
            let description = self.runner.store.redact(&effect).await;
            control.pending_effects.push(PendingEffect { description });
            executor.checkpoint(Some(control), None).await?;
        }
        let interruptible = executor.streaming() || matches!(step, ExecutorStep::Run { .. } | ExecutorStep::GenerateImage { .. } | ExecutorStep::PluginTool { .. });
        if let Some(summary) = running_step_summary(&step) {
            let summary = self.runner.store.redact(&summary).await;
            self.role_event(node, &model, RoleStatus::Running, summary, TokenUsage::default()).await?;
        }
        let action = executor.execute_step(step, Some(conversations));
        let result = if interruptible {
            self.wait(Some(stop), async { Ok(action.await) }).await
        } else {
            Ok(action.await)
        };
        let operation_usage = executor.take_usage();
        usage.add(operation_usage);
        let event = match result {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                self.charge(usage, 0).await?;
                self.role_event(node, &model, RoleStatus::Failed,
                    crate::util::scrub(&error.to_string()), usage).await?;
                return Err(RoleError::new(error.to_string()).into());
            }
            Err(error) => {
                // A read can still be running after the provider committed.
                // Preserve its pending call before billing so resume closes
                // the call instead of billing the frozen decision again.
                if control.pending_effects.len() == depth && operation_usage.total() > 0 {
                    executor.checkpoint(None::<&()>, None).await?;
                }
                self.charge_interrupted(node, &model, usage, 0, &error).await?;
                return Err(error);
            }
        };
        executor.record_decision(profile, read_plan);
        self.record_operation_result(executor, control, user_seq).await?;
        if self.memory_enabled().await {
            if let Some((text, truncated)) = executor.latest_evidence() {
                let evidence = self.runner.store.memory_evidence_bounded(
                    self.task, "tool_observation", &text, truncated,
                ).await?;
                executor.set_latest_evidence_id(evidence.id);
            }
        }
        let failed = matches!(&event.kind, EventKind::ToolCall(call)
            if call.error.is_some() || call.exit_code.is_some_and(|code| code != 0));
        let completion = match &event.kind {
            EventKind::ExecutorExited { reason, .. } => Some(reason.clone()),
            _ => None,
        };
        if !waiting {
            if let Some(summary) = executor.terminal_summary() {
                control.review.proposal = Some((summary, user_seq));
                control.review.outcome = None;
            }
        }
        let delegation = executor.delegation();
        let delegation_step = if let Some((_, checks)) = &delegation {
            for check in checks {
                if !control.review.requested.checks.contains(check) { control.review.requested.checks.push(check.clone()); }
            }
            executor.track_workspace().await?;
            Some(executor.begin_delegation())
        } else {
            control.pending_effects.truncate(depth);
            None
        };
        // Exactly one result checkpoint. A delegate keeps its in-flight
        // marker until the children have returned and integration is recorded.
        let store = &self.runner.store;
        let draft = if waiting || node.id != self.root || completion.is_none() {
            self.activity_draft(node, executor).await
        } else { None };
        let activity = if let Some(message) = draft {
            let mut acquisition = None;
            if message.kind == ChatKind::Tool {
                executor.set_latest_activity_id(message.id);
                if self.runner.memory.is_some() {
                    acquisition = executor.tool_acquisition();
                    if let Some(tool) = &mut acquisition {
                        tool.intent = store.redact(&tool.intent).await;
                    }
                }
            }
            Some(crate::chat::ExecutionMessage { message, acquisition })
        } else { None };
        let indexed = activity.as_ref().is_some_and(|a| a.acquisition.is_some());
        executor.checkpoint(Some(control), activity).await?;
        if indexed {
            if let Some(memory) = &self.runner.memory {
                memory.acquisition_ready.notify_one();
            }
        }
        self.charge(usage, 1).await?;
        self.role_event(node, &model, RoleStatus::Completed, "执行步骤完成".into(), usage).await?;
        control.midrun.observe_event(&event.kind, executor.current_phase());
        self.emit(node.id, event.kind, event.intent).await?;
        if let Some((tasks, integration_checks)) = delegation {
            let workspace = executor.workspace();
            let mut parent = node.clone();
            if !waiting {
                let target = summarize_subtask_targets(&tasks.tasks);
                parent.set_waiting(AgentWaitReason::Subtasks, target);
                self.save_node(&parent).await?;
            }
            let step = delegation_step.expect("delegation was announced");
            let result = Box::pin(self.delegate_with_chat(
                &parent, &workspace, tasks, executor, user_seq, control,
            )).await?;
            if !integration_checks.is_empty() {
                // A pre-merge result cannot attest to this integration.
                let checks = &mut control.review.acceptance_checks;
                let before = checks.len();
                checks.retain(|r| !integration_checks.contains(&r.command));
                if checks.len() != before {
                    if checks.is_empty() { control.review.receipt_revision = None; }
                    executor.stage_checks(checks);
                }
            }
            executor.finish_delegation(step, result);
            control.pending_effects.truncate(depth);
            executor.checkpoint(Some(control), None).await?;
            if !waiting {
                parent.clear_waiting(AgentStatus::Running);
                self.save_node(&parent).await?;
            }
        }
        Ok((completion, failed))
    }
    async fn delegate(
        self: &Arc<Self>,
        parent: &AgentNode,
        parent_effort: polaris_core::ReasoningEffort,
        workspace: &std::path::Path,
        delegation: Delegation,
        economy: Option<RoleSettings>,
        notices: Option<tokio::sync::mpsc::UnboundedSender<WaitingTrigger>>,
    ) -> Result<DelegationResult> {
        let stop = self.runner.active_roles.token(parent.id).expect("delegating role is active");
        let source = Snapshot::capture_async(workspace.to_owned()).await?;
        let shared_context = delegation.shared_context.clone();
        let tasks = delegation.tasks;
        let parent_effort = &parent_effort;
        let mut children = tokio::task::JoinSet::new();
        let mut observations = Vec::new();
        let mut paused_for_update = false;
        let mut reservations = DelegationReservations { active: &self.delegated_in_flight, ids: Vec::new() };
        let mut prepared = Vec::with_capacity(tasks.len());
        for task in tasks {
            if self.all_roles && task.reasoning_effort.as_ref().is_some_and(|effort| effort != parent_effort) {
                observations.push(format!("{}：此任务所有角色的思考强度已固定为 {}，请省略该参数重新委派。",
                    task.title, parent_effort.as_str()));
                continue;
            }
            if stop.is_cancelled() {
                break;
            }
            if self.is_updating() {
                paused_for_update = true;
                break;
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
            let mut economy_selected = false;
            let mut model_binding = match task.model {
                Some(model) => {
                    if task.economy {
                        tracing::info!(
                            task = %self.task,
                            child = %task.title,
                            explicit_model = %model,
                            reason = "explicit_model",
                            "skipped economy worker for subtask"
                        );
                    }
                    match self.delegated_binding(task.role.into(), &model).await? {
                        Some(binding) => Some(binding),
                        None => {
                            observations.push(format!(
                                "{}：已连接的模型服务未列出 {model}，子任务未启动。",
                                task.title
                            ));
                            continue;
                        }
                    }
                }
                None => match previous.as_ref().and_then(|node| node.model_binding.clone()) {
                    Some(prior) => {
                        if task.economy {
                            tracing::info!(
                                task = %self.task,
                                child = %task.title,
                                reason = "resume_agent",
                                "skipped economy worker for subtask"
                            );
                        }
                        Some(prior)
                    }
                    None if task.economy => {
                        if task.resume_agent.is_some() {
                            tracing::info!(
                                task = %self.task,
                                child = %task.title,
                                reason = "resume_agent",
                                "skipped economy worker for subtask"
                            );
                            None
                        } else if AgentRole::from(task.role) != AgentRole::Executor {
                            tracing::info!(
                                task = %self.task,
                                child = %task.title,
                                role = ?AgentRole::from(task.role),
                                reason = "non_executor_role",
                                "skipped economy worker for subtask"
                            );
                            None
                        } else if let Some(econ) = economy.as_ref() {
                            let effort_ok = match task.reasoning_effort.as_ref() {
                                None => true,
                                Some(requested) => {
                                    if let Some(selection) = self.runner.config.roles.dynamic_models() {
                                        selection
                                            .models
                                            .economy_supports_effort(
                                                &econ.profile_id,
                                                &econ.model_override,
                                                requested,
                                            )
                                            .await
                                    } else {
                                        requested == parent_effort
                                    }
                                }
                            };
                            if effort_ok {
                                economy_selected = true;
                                Some(econ.clone())
                            } else {
                                tracing::info!(
                                    task = %self.task,
                                    child = %task.title,
                                    economy_model = %econ.model_override,
                                    requested_effort = task.reasoning_effort.as_ref().map(|e| e.as_str()).unwrap_or(""),
                                    reason = "unsupported_effort",
                                    "skipped economy worker for subtask"
                                );
                                None
                            }
                        } else {
                            tracing::info!(
                                task = %self.task,
                                child = %task.title,
                                reason = "economy_unavailable",
                                "skipped economy worker for subtask"
                            );
                            None
                        }
                    }
                    None => None,
                },
            };
            // A per-child choice overrides the role plan. A technical director's
            // children inherit the director's own effort, including overrides.
            if task.reasoning_effort.is_some() || parent.role != AgentRole::Assistant || model_binding.is_some() {
                let role = task.role.into();
                let mut binding = match model_binding {
                    Some(binding) => binding,
                    None => {
                        self.binding(role).await?;
                        self.runner.store.task_model_plan(self.task).await?
                            .map(|plan| plan.role(role).clone()).unwrap_or_default()
                    }
                };
                binding.reasoning_effort = task.reasoning_effort.or_else(|| {
                    previous
                        .as_ref()
                        .and_then(|node| node.model_binding.as_ref()?.reasoning_effort.clone())
                        .or_else(|| binding.reasoning_effort.clone())
                });
                let effective = if let Some(selection) = self.runner.config.roles.dynamic_models() {
                    selection.models.assigned_model(&binding, parent_effort).await
                        .map_err(|e| RoleError::new(e.to_string()))?.effort
                } else {
                    binding.reasoning_effort.unwrap_or_else(|| parent_effort.clone())
                };
                if economy_selected {
                    tracing::info!(
                        task = %self.task,
                        child = %task.title,
                        economy_model = %binding.model_override,
                        effort = %effective.as_str(),
                        "delegated subtask to economy worker"
                    );
                }
                binding.reasoning_effort = Some(effective);
                model_binding = Some(binding);
            }
            let id = previous.as_ref().map_or_else(AgentId::new, |node| node.id);
            if !reservations.reserve(id) {
                observations.push(format!("{}：角色已有未合并的委派。", task.title));
                continue;
            }
            let instruction = if let Some(previous) = &previous {
                if self.runner.store.has_context_state(self.task, id, "executor").await? {
                    format!("Continue your previous assignment using the current role's durable history. Prior outcome: {}\nNew assignment: {}",
                        previous.result, task.instruction)
                } else {
                    let history = self.runner.store.retry_context(self.task, id).await?.continuation();
                    format!(
                        "Continue from your previous assignment in the current workspace. Prior instruction: {}\nPrior outcome: {}\nRecoverable role history: {}\nNew assignment: {}",
                        previous.instruction, previous.result, history, task.instruction,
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
                wait_reason: None,
                wait_target: None,
                result: format!("工作副本：{}", checkout.path().display()),
            };
            self.save_node(&node).await?;
            if previous.is_some() || !task.activity_ids.is_empty() {
                self.runner.store.put_context_state(self.task, id, "inherited-activity", &task.activity_ids).await?;
            }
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
            let fresh = previous.is_none() && checkout.matches_source(&source);
            prepared.push((node, checkout, fresh));
        }
        let candidates: Vec<_> = prepared
            .iter()
            .map(|(node, _, fresh)| discovery::DiscoveryCandidate {
                title: node.title.as_str(),
                fresh: *fresh,
                key: discovery::DiscoveryGroupKey {
                    role: node.role,
                    binding: node.model_binding.clone(),
                },
            })
            .collect();
        let plan = Discovery::plan_groups(shared_context.as_deref(), &candidates);
        if shared_context.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            tracing::info!(
                task = %self.task,
                total = prepared.len(),
                groups = plan.group_count,
                grouped = plan.grouped_tasks,
                independent = prepared.len().saturating_sub(plan.grouped_tasks),
                skipped_reason = ?plan.skipped_reason,
                "planned shared discovery groups"
            );
        }
        let mut active_discoveries: Vec<Arc<Discovery>> = Vec::new();
        for group in plan.groups.iter().flatten() {
            if !active_discoveries.iter().any(|existing| Arc::ptr_eq(existing, group)) {
                active_discoveries.push(Arc::clone(group));
            }
        }
        // Schedule descendants separately rather than polling the full tree on one stack.
        for ((node, checkout, _), common) in prepared.into_iter().zip(plan.groups) {
            let context = Arc::clone(self);
            children.spawn(async move {
                let result = context.node(node.clone(), checkout.path().to_owned(), common).await;
                (node, checkout, result)
            });
        }
        // Keep each checkout until all workers are quiescent, then integrate serially.
        let mut finished = Vec::new();
        while let Some(child) = children.join_next().await {
            let (mut node, mut checkout, result) = match child {
                Ok(tuple) => tuple,
                Err(error) => {
                    tracing::error!(
                        task = %self.task,
                        parent = %parent.id,
                        %error,
                        "delegated child task join failed; draining remaining siblings"
                    );
                    observations.push(format!(
                        "子任务执行异常中止：{}",
                        crate::util::scrub(&error.to_string())
                    ));
                    continue;
                }
            };
            if matches!(&result, Err(OrchestratorError::PausedForUpdate)) {
                paused_for_update = true;
                checkout.retain_if_interrupted();
                reservations.release(node.id);
                continue;
            }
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
                if !children.is_empty() && !self.is_updating() {
                    if let Some(notices) = &notices {
                        let _ = notices.send(WaitingTrigger::ChildFailed {
                            id: node.id, title: node.title, result: node.result,
                        });
                    }
                }
            } else {
                finished.push((node, checkout, result));
            }
        }
        // Release any external shared-discovery checkpoints once all siblings in the batch have settled.
        for discovery in active_discoveries {
            discovery.finish().await;
        }
        if paused_for_update {
            for (_, mut checkout, _) in finished {
                checkout.retain_if_interrupted();
            }
            return Err(OrchestratorError::PausedForUpdate);
        }
        let mut merged_count = 0;
        let mut workspace_changed = false;
        for (mut node, mut checkout, result) in finished {
            let mut merged = false;
            let mut merge_failed = false;
            let worker_succeeded = result.is_ok();
            let result = match result {
                Ok(ReviewedCompletion { summary, revision, passed_branch_checks, .. }) if !stop.is_cancelled() => {
                    match checkout.integrate_async(workspace.to_owned()).await {
                        Ok(changed) => {
                            self.runner.store.complete_role_deliveries(self.task, node.id, revision).await?;
                            merged = true;
                            merged_count += 1;
                            workspace_changed |= changed;
                            let mut merged_result = format!("{summary}\n子任务已合并");
                            if !passed_branch_checks.is_empty() {
                                let mut commands = Vec::with_capacity(passed_branch_checks.len());
                                for command in &passed_branch_checks {
                                    commands.push(self.runner.store.redact(command).await);
                                }
                                merged_result.push_str(&format!(
                                    "\n分支副本检查已通过（退出码 0，合入前）：{}",
                                    serde_json::json!(commands)
                                ));
                            }
                            merged_result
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
        Ok(DelegationResult {
            observations: observations.join("\n"),
            merged: merged_count,
            workspace_changed,
        })
    }
}

fn summarize_subtask_targets(tasks: &[crate::executor::DelegatedTask]) -> Option<String> {
    let titles: Vec<&str> = tasks
        .iter()
        .map(|task| task.title.trim())
        .filter(|title| !title.is_empty())
        .collect();
    match titles.as_slice() {
        [] => None,
        [one] => Some((*one).to_owned()),
        [first, second] => Some(format!("{first}, {second}")),
        [first, second, rest @ ..] => Some(format!("{first}, {second} (+{})", rest.len())),
    }
}

fn format_owned_task_target(title: Option<&str>, goal: Option<&str>, task: TaskId) -> String {
    if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) {
        return title.to_owned();
    }
    if let Some(first_line) = goal
        .and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
    {
        if first_line.chars().count() > 48 {
            let prefix: String = first_line.chars().take(47).collect();
            return format!("{prefix}…");
        }
        return first_line.to_owned();
    }
    task.to_string().chars().take(8).collect()
}

fn is_routine_passing_review(
    all_roles: bool,
    has_explicit_effort: bool,
    has_manual_qa_effort: bool,
    had_rejection: bool,
    verification: &Verification,
    check_results: &[CheckResult],
    review_reasons: &[String],
) -> bool {
    if all_roles
        || has_explicit_effort
        || has_manual_qa_effort
        || had_rejection
        || !verification.criteria.is_empty()
        || check_results.is_empty()
    {
        return false;
    }
    let all_checks_passed = check_results.iter().all(|check| check.exit_code == 0)
        && verification.checks.iter().all(|required| {
            check_results
                .iter()
                .any(|check| &check.command == required && check.exit_code == 0)
        });
    if !all_checks_passed {
        return false;
    }
    let high_risk_reason = review_reasons.iter().any(|reason| {
        matches!(
            reason.as_str(),
            "workspace changes not covered by verified writes"
                | "write has no verified receipt"
                | "write attempt without verified receipt"
                | "write receipts do not match a current workspace delta"
                | "unresolved independent review rejection"
                | "completion claim without supporting operation evidence"
                | "recovery of unfinished work"
        )
    });
    !high_risk_reason
}

fn summarize_review_evidence(
    events: &[Event],
    paths: Option<&str>,
    redact: impl Fn(&str) -> String,
) -> Vec<String> {
    let mut evidence: Vec<String> = paths
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(&redact)
        .collect();
    if !events.is_empty() {
        let mut writes = 0usize;
        let mut commands = 0usize;
        let mut reads = 0usize;
        for event in events {
            if let EventKind::ToolCall(call) = &event.kind {
                match call.tool.as_str() {
                    "edit" | "replace" | "write" => writes += 1,
                    "run" => commands += 1,
                    "read" | "inspect" | "recall" | "search" => reads += 1,
                    _ if call.command.is_some() => commands += 1,
                    _ => {}
                }
            }
        }
        let mut breakdown = Vec::new();
        if writes > 0 {
            breakdown.push(format!("{writes} 次文件改动"));
        }
        if commands > 0 {
            breakdown.push(format!("{commands} 次命令执行"));
        }
        if reads > 0 {
            breakdown.push(format!("{reads} 次代码查阅"));
        }
        let summary = if breakdown.is_empty() {
            format!("执行轨迹：共 {} 条记录", events.len())
        } else {
            format!("执行轨迹：共 {} 条记录（{}）", events.len(), breakdown.join(" · "))
        };
        evidence.push(summary);
    }
    evidence
}

const MAX_PAUSE_REASON_CHARS: usize = 140;

fn strip_pause_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    for prefix in ["任务暂停：", "任务暂停:", "Paused:", "paused:"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    trimmed
}

fn extract_polaris_summary_headline(raw: &str) -> Option<String> {
    let mut in_summary = false;
    let mut fallback_summary: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if !in_summary {
            if trimmed.starts_with("```polaris-summary") {
                in_summary = true;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("title:") {
            let value = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        } else if fallback_summary.is_none() {
            if let Some(rest) = trimmed.strip_prefix("summary:") {
                let value = rest.trim().trim_matches('"').trim_matches('\'').trim();
                if !value.is_empty() {
                    fallback_summary = Some(value.to_owned());
                }
            }
        }
    }
    fallback_summary
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_bracket) = rest.find('[') {
        out.push_str(&rest[..open_bracket]);
        let after_bracket = &rest[open_bracket + 1..];
        let Some(close_bracket) = after_bracket.find("](") else {
            out.push('[');
            rest = after_bracket;
            continue;
        };
        let label = &after_bracket[..close_bracket];
        let after_paren = &after_bracket[close_bracket + 2..];
        let Some(close_paren) = after_paren.find(')') else {
            out.push('[');
            rest = after_bracket;
            continue;
        };
        out.push_str(label);
        rest = &after_paren[close_paren + 1..];
    }
    out.push_str(rest);
    out
}

fn clean_markdown_line(line: &str) -> String {
    let mut s = line.trim();
    // Strip leading heading hashes and blockquotes.
    while let Some(rest) = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix('>'))
    {
        s = rest.trim_start();
    }
    // Strip unordered or simple ordered list markers.
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("• "))
    {
        s = rest.trim_start();
    } else if let Some(dot) = s.find(". ") {
        if dot > 0 && dot <= 3 && s[..dot].bytes().all(|b| b.is_ascii_digit()) {
            s = s[dot + 2..].trim_start();
        }
    }
    let linked = strip_markdown_links(s);
    let cleaned = linked
        .replace("**", "")
        .replace("__", "")
        .replace('`', "");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_structural_noise(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.starts_with("```") {
        return true;
    }
    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        return true;
    }
    trimmed.len() >= 3
        && (trimmed.bytes().all(|b| b == b'-')
            || trimmed.bytes().all(|b| b == b'*')
            || trimmed.bytes().all(|b| b == b'_'))
}

fn contains_blocker_keyword(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains("阻塞")
        || text.contains("卡住")
        || text.contains("暂停原因")
        || lower.contains("blocker")
        || lower.contains("blocked")
        || lower.contains("blocking")
}

fn has_substantive_after_colon(text: &str) -> bool {
    for sep in ['：', ':'] {
        if let Some((_, after)) = text.split_once(sep) {
            if after.trim().chars().count() >= 4 {
                return true;
            }
        }
    }
    false
}

fn truncate_pause_headline(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_PAUSE_REASON_CHARS {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(MAX_PAUSE_REASON_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Condense a potentially long Markdown `blocked` explanation into a clean,
/// readable single-line headline suitable for the compact pause banner.
pub(crate) fn summarize_pause_reason(raw: &str) -> String {
    let stripped = strip_pause_prefix(raw);
    if stripped.is_empty() {
        return "请查看对话中的详细说明".into();
    }
    if let Some(headline) = extract_polaris_summary_headline(stripped) {
        let clean = clean_markdown_line(&headline);
        if !clean.is_empty() {
            return truncate_pause_headline(&clean);
        }
    }

    let lines: Vec<&str> = stripped.lines().collect();
    if lines.len() > 1 {
        let mut in_fence = false;
        let mut in_details = false;
        let mut pending_blocker_heading = false;
        for line in &lines {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            let lower_trim = trimmed.to_ascii_lowercase();
            if lower_trim.starts_with("<details") {
                in_details = true;
                continue;
            }
            if lower_trim.starts_with("</details") {
                in_details = false;
                continue;
            }
            if in_details || is_structural_noise(trimmed) {
                continue;
            }
            let cleaned = clean_markdown_line(trimmed);
            if cleaned.is_empty() {
                continue;
            }
            if pending_blocker_heading {
                return truncate_pause_headline(&cleaned);
            }
            let is_heading_or_bold_lead = trimmed.starts_with('#')
                || trimmed.starts_with("**")
                || trimmed.starts_with("- **")
                || trimmed.starts_with("* **");
            if is_heading_or_bold_lead && contains_blocker_keyword(&cleaned) {
                if has_substantive_after_colon(&cleaned) {
                    return truncate_pause_headline(&cleaned);
                }
                pending_blocker_heading = true;
            }
        }
    }

    let mut in_fence = false;
    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || is_structural_noise(trimmed) {
            continue;
        }
        let cleaned = clean_markdown_line(trimmed);
        if !cleaned.is_empty() {
            return truncate_pause_headline(&cleaned);
        }
    }
    "请查看对话中的详细说明".into()
}

impl RunContext {
    async fn maybe_run_midrun_audit(
        self: &Arc<Self>,
        node: &mut AgentNode,
        executor: &mut Executor,
        control: &mut ExecutionControl,
        stop: &CancellationToken,
        user_seq: u64,
    ) -> Result<()> {
        if control.midrun.last_user_seq != user_seq {
            if control.midrun.last_user_seq != 0 {
                control.midrun.on_new_user_turn();
            }
            control.midrun.last_user_seq = user_seq;
        }

        let tuning = self.runner.store.tuning();
        let Some(trigger) = control.midrun.evaluate_trigger(&tuning) else {
            return Ok(());
        };

        if self.check_budget().await.is_err() || self.check_request_admission().is_err() {
            return Ok(());
        }

        let Ok(binding) = self.binding(AgentRole::QualityGate).await else {
            control.midrun.record_audit(
                &trigger,
                &crate::qa::midrun::MidrunAuditOutcome::Skipped {
                    reason: "quality_gate_binding_unavailable".into(),
                    permanent: true,
                },
                0,
                TokenUsage::default(),
            );
            executor.checkpoint(Some(control), None).await?;
            return Ok(());
        };

        let is_root = node.parent_id.is_none();
        let assignment = if is_root {
            self.root_followup
                .as_ref()
                .map_or(self.goal.text.as_str(), |(original, _)| original.as_str())
        } else {
            node.instruction.as_str()
        };
        let guidance = self
            .runner
            .store
            .review_guidance(self.task, node.id, user_seq, 0)
            .await
            .unwrap_or_default();
        let later_user_corrections: Vec<String> = guidance
            .iter()
            .filter(|m| m["sender"]["type"] == "user")
            .filter_map(|m| m["content"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != assignment.trim())
            .map(str::to_owned)
            .collect();
        let user_guidance_refs: Vec<&str> = guidance
            .iter()
            .rev()
            .filter(|m| m["sender"]["type"] == "user")
            .filter_map(|m| m["content"].as_str())
            .collect();
        let preferred_language = self
            .runner
            .store
            .preferred_user_language(self.task, &user_guidance_refs)
            .await
            .ok()
            .flatten();

        let review_roles = self
            .runner
            .store
            .review_roles(self.task, node.id)
            .await
            .unwrap_or_else(|_| HashSet::from([node.id]));
        let execution_events = self
            .runner
            .store
            .review_events(self.task, self.event_start, node.id, &review_roles)
            .await
            .unwrap_or_default();
        let workspace_changes = executor
            .workspace_evidence()
            .await
            .ok()
            .flatten()
            .map(|e| e.paths);

        let quality = {
            let mut review_role = self.qa_node.lock().await;
            self.quality_node(&mut review_role).await?
        };
        let qa = self
            .reviewer
            .get_or_init(|| async {
                let client = binding
                    .client
                    .execution_session()
                    .unwrap_or_else(|| binding.client.clone());
                let limits = self.model_limits(&quality, &binding.model).await;
                QualityGate::new(
                    self.runner.scoped_client(
                        self.task,
                        &quality,
                        client,
                        self.allowance.clone(),
                        limits,
                    ),
                    binding.model.clone(),
                    self.runner.store.clone(),
                    quality.id,
                )
                .with_context(self.runner.config.context.clone())
                .with_limits(limits)
            })
            .await;

        let dod = control.review.verification(false);
        let audit_input = crate::qa::midrun::MidrunAuditInput {
            task_id: self.task,
            subject: node.id,
            user_original_goal: assignment,
            later_user_corrections: &later_user_corrections,
            dod: &dod,
            trigger: &trigger,
            workspace_changes: workspace_changes.as_deref(),
            events: &execution_events,
            preferred_language,
        };

        let (outcome, usage, latency_ms) = self
            .wait_model(Some(stop), async {
                Ok(qa.audit_midrun(Some(&binding.model), &audit_input).await)
            })
            .await?;

        if usage.total() > 0 {
            self.charge(usage, 0).await?;
        }
        control
            .midrun
            .record_audit(&trigger, &outcome, latency_ms, usage);

        match &outcome {
            crate::qa::midrun::MidrunAuditOutcome::OnTrack { rationale } => {
                let summary = if rationale.is_empty() {
                    format!("中段只读审计通过（静默放行，耗时 {latency_ms} ms）")
                } else {
                    format!("中段只读审计通过（耗时 {latency_ms} ms）：{rationale}")
                };
                self.role_event(&quality, &binding.model, RoleStatus::Completed, summary, usage)
                    .await?;
                self.runner
                    .store
                    .put_decision(&Decision {
                        id: DecisionId::new(),
                        task_id: self.task,
                        agent_id: node.id,
                        applies_at: self.runner.store.last_event_seq(self.task).await?,
                        deviation: DeviationLevel::None,
                        level: InterventionLevel::Allow,
                        rationale: rationale.clone(),
                        instruction: None,
                        confidence: 0.85,
                    })
                    .await?;
            }
            crate::qa::midrun::MidrunAuditOutcome::CourseCorrect {
                deviation_types,
                preserve,
                correction,
                rationale,
            } => {
                let intervention = crate::qa::midrun::format_correction_intervention(
                    deviation_types,
                    preserve,
                    correction,
                    preferred_language,
                );
                let summary = format!(
                    "中段独立审计发出纠偏（耗时 {latency_ms} ms）：{}",
                    if rationale.is_empty() {
                        correction.as_str()
                    } else {
                        rationale.as_str()
                    }
                );
                self.role_event(&quality, &binding.model, RoleStatus::Completed, summary, usage)
                    .await?;
                self.runner
                    .store
                    .put_decision(&Decision {
                        id: DecisionId::new(),
                        task_id: self.task,
                        agent_id: node.id,
                        applies_at: self.runner.store.last_event_seq(self.task).await?,
                        deviation: DeviationLevel::Moderate,
                        level: InterventionLevel::Correct,
                        rationale: rationale.clone(),
                        instruction: Some(intervention.clone()),
                        confidence: 0.9,
                    })
                    .await?;
                executor.inject_intervention(intervention);
            }
            crate::qa::midrun::MidrunAuditOutcome::Skipped { reason, .. } => {
                tracing::debug!(
                    task_id = %self.task,
                    agent_id = %node.id,
                    %reason,
                    "mid-run audit skipped safely"
                );
            }
        }

        executor.checkpoint(Some(control), None).await?;
        Ok(())
    }

    async fn record_midrun_delivery_outcome(
        &self,
        node: &AgentNode,
        control: &mut ExecutionControl,
        passed: bool,
    ) {
        let Some(attribution) = control.midrun.note_final_qa_verdict(passed) else {
            return;
        };
        let model_id = node
            .model_binding
            .as_ref()
            .map(|b| b.model_override.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "quality_gate".into());
        let connection_id = node
            .model_binding
            .as_ref()
            .map(|b| b.profile_id.clone())
            .unwrap_or_default();
        let transport = self
            .runner
            .store
            .latest_agent_transport(self.task, node.id)
            .await
            .unwrap_or(polaris_core::ExecutionTransport::Functions);
        let profile = self
            .runner
            .store
            .resolve_prompt_profile_for(&model_id, None);
        let detail = serde_json::to_string(&attribution).ok();
        self.runner
            .store
            .record_behavior_event(crate::calibration::BehaviorEventInput {
                task_id: self.task,
                workspace: String::new(),
                agent_id: Some(node.id),
                role: AgentRole::QualityGate,
                connection_id,
                model: model_id,
                transport,
                profile,
                kind: crate::calibration::BehaviorEventKind::MidrunAuditOutcome,
                detail,
            })
            .await;
    }
}

#[cfg(test)]
mod wait_target_tests {
    use super::*;
    use crate::executor::{DelegatedRole, DelegatedTask};

    fn task_with_title(title: &str) -> DelegatedTask {
        DelegatedTask {
            resume_agent: None,
            activity_ids: Vec::new(),
            title: title.into(),
            instruction: String::new(),
            role: DelegatedRole::Executor,
            model: None,
            economy: false,
            reasoning_effort: None,
            dod: Verification::default(),
        }
    }

    #[test]
    fn summarize_subtask_targets_handles_zero_one_two_and_more() {
        assert_eq!(summarize_subtask_targets(&[task_with_title("   ")]), None);
        assert_eq!(
            summarize_subtask_targets(&[task_with_title(" API ")],),
            Some("API".into())
        );
        assert_eq!(
            summarize_subtask_targets(&[task_with_title("API"), task_with_title("UI")]),
            Some("API, UI".into())
        );
        assert_eq!(
            summarize_subtask_targets(&[
                task_with_title("API"),
                task_with_title("  "),
                task_with_title("UI"),
                task_with_title("QA"),
                task_with_title("Docs"),
            ]),
            Some("API, UI (+2)".into())
        );
    }

    #[test]
    fn format_owned_task_target_falls_back_from_title_to_goal_to_short_id() {
        let task = TaskId::new();
        assert_eq!(
            format_owned_task_target(Some("  Sync plugin  "), Some("Long goal"), task),
            "Sync plugin"
        );
        let long_cjk = format!("\n  {}\nsecond line", "中文目标测试".repeat(12));
        let truncated = format_owned_task_target(Some("  "), Some(&long_cjk), task);
        assert_eq!(truncated.chars().count(), 48);
        assert!(truncated.ends_with('…'));

        let short_id = format_owned_task_target(None, Some("   \n  "), task);
        assert_eq!(short_id, task.to_string().chars().take(8).collect::<String>());
        assert_eq!(short_id.len(), 8);
    }

    #[test]
    fn summarize_review_evidence_replaces_event_id_spam_with_files_and_trace_summary() {
        let task = TaskId::new();
        let mk = |seq: u64, tool: &str, command: Option<&str>| Event {
            seq: EventSeq(seq),
            task_id: task,
            agent_id: None,
            timestamp: chrono::Utc::now(),
            kind: EventKind::ToolCall(ToolCall {
                tool: tool.into(),
                file: None,
                command: command.map(str::to_owned),
                lines_changed: None,
                exit_code: Some(0),
                timeout: None,
                error: None,
                required: None,
            }),
            executor_intent: None,
        };
        let events = vec![
            mk(11, "read", None),
            mk(12, "inspect", None),
            mk(13, "replace", None),
            mk(14, "run", Some("cargo test")),
        ];
        let evidence = summarize_review_evidence(
            &events,
            Some("modified: crates/polaris-runtime/src/qa.rs\nadded: docs/note.md\n"),
            |s| s.to_owned(),
        );
        assert_eq!(
            evidence,
            vec![
                "modified: crates/polaris-runtime/src/qa.rs",
                "added: docs/note.md",
                "执行轨迹：共 4 条记录（1 次文件改动 · 1 次命令执行 · 2 次代码查阅）",
            ]
        );
        assert!(evidence.iter().all(|line| !line.contains("事件 #")));
    }

    #[test]
    fn routine_passing_review_policy_requires_clean_passing_checks_and_no_overrides() {
        let passing = [CheckResult {
            command: "cargo test".into(),
            review_intent: None,
            exit_code: 0,
            stdout: "ok".into(),
            stderr: String::new(),
            truncated: false,
        }];
        let dod = Verification {
            criteria: vec![],
            checks: vec!["cargo test".into()],
        };
        let normal_reasons = vec![
            "source, configuration or non-document edit requires semantic verification".to_owned(),
        ];
        assert!(is_routine_passing_review(
            false, false, false, false, &dod, &passing, &normal_reasons
        ));
        // Any override, manual QA effort, prior rejection, explicit criteria, failed/missing check, or risky reason disables downgrade.
        assert!(!is_routine_passing_review(
            true, false, false, false, &dod, &passing, &normal_reasons
        ));
        assert!(!is_routine_passing_review(
            false, true, false, false, &dod, &passing, &normal_reasons
        ));
        assert!(!is_routine_passing_review(
            false, false, true, false, &dod, &passing, &normal_reasons
        ));
        assert!(!is_routine_passing_review(
            false, false, false, true, &dod, &passing, &normal_reasons
        ));
        let mut with_criteria = dod.clone();
        with_criteria.criteria.push("verify UX".into());
        assert!(!is_routine_passing_review(
            false, false, false, false, &with_criteria, &passing, &normal_reasons
        ));
        let mut failed = passing.clone();
        failed[0].exit_code = 1;
        assert!(!is_routine_passing_review(
            false, false, false, false, &dod, &failed, &normal_reasons
        ));
        assert!(!is_routine_passing_review(
            false, false, false, false, &dod, &[], &normal_reasons
        ));
        for reason in [
            "workspace changes not covered by verified writes",
            "completion claim without supporting operation evidence",
            "recovery of unfinished work",
        ] {
            assert!(!is_routine_passing_review(
                false, false, false, false, &dod, &passing, &[reason.to_owned()]
            ));
        }
    }

    #[test]
    fn summarize_pause_reason_prefers_polaris_summary_title_and_blocker_heading() {
        let with_summary = "```polaris-summary\ntitle: 仅平滑重启切流被僵死任务阻塞\nstatus: warn\nsummary: 详细摘要\n```\n\n正文内容";
        assert_eq!(
            summarize_pause_reason(with_summary),
            "仅平滑重启切流被僵死任务阻塞"
        );

        let apology_then_blocker = "\
补充修正说明：上一条回复中我跳过了构建步骤。

### 本次已补齐的交付步骤
- **已完成 Release 构建**：产出新版 `Polaris.app`。

### 当前唯一阻塞：平滑重启排空被单个无响应并发任务卡住
- 请先处理并发任务 [任务 A](polaris://conversation/1234)。";
        assert_eq!(
            summarize_pause_reason(apology_then_blocker),
            "当前唯一阻塞：平滑重启排空被单个无响应并发任务卡住"
        );

        let bare_blocker_heading = "\
已完成所有测试。

### 阻塞原因
请先完成 **GitHub OAuth** 登录授权后再点击继续。";
        assert_eq!(
            summarize_pause_reason(bare_blocker_heading),
            "请先完成 GitHub OAuth 登录授权后再点击继续。"
        );
    }

    #[test]
    fn summarize_pause_reason_preserves_plain_single_line_and_strips_markdown() {
        assert_eq!(
            summarize_pause_reason("请先解锁 1Password 后点击继续。"),
            "请先解锁 1Password 后点击继续。"
        );
        assert_eq!(
            summarize_pause_reason("任务暂停：**需要 [管理员](https://example.com) 审批 `deploy`**"),
            "需要 管理员 审批 deploy"
        );
        let long_text = "这是一条非常长的暂停说明".repeat(20);
        let condensed = summarize_pause_reason(&long_text);
        assert_eq!(condensed.chars().count(), MAX_PAUSE_REASON_CHARS);
        assert!(condensed.ends_with('…'));
    }

    #[tokio::test]
    async fn publish_blocked_explanation_appends_public_reply_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("polaris.db"))
            .await
            .unwrap();
        let task = store
            .queue_task("test blocked".into(), "/tmp/ws", true)
            .await
            .unwrap();
        let root_id = store.agents(task).await.unwrap()[0].id;
        let explanation = "### 当前阻塞\n请先完成外部认证后再继续。";
        let msg = store
            .publish_blocked_explanation(task, root_id, explanation)
            .await
            .unwrap();
        assert_eq!(msg.kind, ChatKind::Reply);
        assert_eq!(msg.content, explanation);
        assert_eq!(msg.review_status, None);
        let messages = store.chat_messages(task).await.unwrap();
        assert!(messages.iter().any(|m| m.id == msg.id && m.content == explanation));
    }
}
