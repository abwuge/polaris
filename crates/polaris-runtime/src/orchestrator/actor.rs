//! Unified asynchronous Actor event loop for all roles (Assistant, TechDirector, Executor).
//!
//! Every role runs the exact same `AgentActor` event loop:
//! - Before each model decision, drain ready mailbox events (strictly P0 -> P1 -> P2) and
//!   fold them into the live `Executor` context, running atomic 3-way merges for completed
//!   children at the parent's step boundary under `WorkspaceLock`.
//! - Check `mailbox.has_p1()` at step boundaries for zero-blocking user-message preemption.
//! - Execute the 5 non-blocking control primitives (`delegate`, `agent_send`, `agent_cancel`,
//!   `agent_status`, `agent_merge`) plus `idle` directly without terminating the model turn.
//! - Suspend naturally in `AgentStatus::Idle` on `mailbox.wait_event()` (zero tokens) when
//!   no independent work remains and active direct children are still running.
//! - Return an objective non-blocking error if `done`/`deliver` is called while active direct
//!   delegated children are still running (independent background `owned_tasks` never block).

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use polaris_core::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::executor::{AgentMergeAction, Delegation, Executor, ExecutorStep, StepEvent};
use crate::llm::TokenUsage;
use crate::roles::RoleError;
use crate::workspace::child_worktree::{
    new_workspace_lock, ChildWorktree, ChildWorktreeMeta, MergeReport, WorkspaceLock,
};

use super::discovery::Discovery;
use super::execution::{
    pending_effect, running_step_summary, summarize_pause_reason, ExecutionControl,
    PendingEffect, ReviewedCompletion,
};
use super::mailbox::{ActorEvent, ActorMailbox, ActorRuntimeRecord};
use super::supervisor::{ActorRegistration, TaskSupervisor};
use super::{OrchestratorError, Result, RoleClient, RunContext};

pub(super) struct ActorSpawn {
    pub node: AgentNode,
    pub workspace: PathBuf,
    pub discovery: Option<Arc<Discovery>>,
    pub worktree: Option<ChildWorktreeMeta>,
    pub auto_merge: bool,
}

impl RunContext {
    /// Entry point for running any role (root or child) through the unified `AgentActor` loop.
    pub(super) fn run_actor(
        self: Arc<Self>,
        supervisor: Arc<TaskSupervisor>,
        spawn: ActorSpawn,
    ) -> BoxFuture<'static, Result<ReviewedCompletion>> {
        Box::pin(async move {
            let mut node = spawn.node;
            let is_root = node.id == self.root;
            let previous_node = if is_root {
                self.round
                    .prior_root
                    .clone()
                    .unwrap_or_else(|| node.clone())
            } else {
                node.clone()
            };

            let stop = supervisor.registry().register(
                ActorRegistration {
                    id: node.id,
                    parent_id: node.parent_id,
                    title: node.title.clone(),
                    role: node.role,
                    worktree: spawn.worktree.clone(),
                    auto_merge: spawn.auto_merge,
                },
                supervisor.root_cancel(),
            );

            node.status = AgentStatus::Running;
            self.save_node(&node).await?;
            let worktree_json = spawn
                .worktree
                .as_ref()
                .and_then(|m| serde_json::to_string(m).ok());
            let _ = self
                .runner
                .store
                .upsert_actor_runtime_state(&ActorRuntimeRecord {
                    task_id: self.task,
                    agent_id: node.id,
                    parent_id: node.parent_id,
                    workspace_path: spawn.workspace.clone(),
                    worktree_meta: worktree_json,
                    status: AgentStatus::Running,
                    auto_merge: spawn.auto_merge,
                })
                .await;

            let mut mailbox = ActorMailbox::new(
                self.runner.store.clone(),
                self.task,
                node.id,
                stop.clone(),
                supervisor.updating(),
            );
            let workspace_lock = new_workspace_lock();

            let result = Box::pin(self.actor_loop(
                &supervisor,
                &mut node,
                spawn.workspace.clone(),
                &workspace_lock,
                &stop,
                &mut mailbox,
                spawn.discovery,
            ))
            .await;

            let cancelled = stop.is_cancelled();
            let result = if cancelled && !(is_root && result.is_ok()) {
                Err(OrchestratorError::Cancelled)
            } else {
                result
            };

            // On non-update failure/cancellation, request cooperative stop of owned tasks.
            if result.is_err() && !matches!(&result, Err(OrchestratorError::PausedForUpdate)) {
                if let Some(dispatch) = &self.runner.chat_dispatch {
                    let owner = TaskOwner {
                        task_id: self.task,
                        agent_id: node.id,
                    };
                    if let Ok(owned) = self.runner.store.owned_tasks(owner).await {
                        for child in owned {
                            if matches!(child.status, TaskStatus::Pending | TaskStatus::Running) {
                                dispatch(child.id, crate::TaskDispatch::Stop);
                            }
                        }
                    }
                }
            }

            // On PausedForUpdate, keep actor_runtime_state + worktrees intact for hot resume.
            if matches!(&result, Err(OrchestratorError::PausedForUpdate)) {
                if is_root && self.previous_status.is_some() {
                    node = previous_node;
                } else if is_root {
                    node.status = AgentStatus::Pending;
                }
                self.save_node(&node).await?;
                return result;
            }

            let recovery_path = spawn.workspace.display().to_string();
            match &result {
                Ok(completion) if is_root && completion.preserved_status.is_some() => {
                    node = previous_node;
                    supervisor
                        .registry()
                        .mark_terminal(node.id, node.status, node.result.clone(), true);
                }
                Ok(completion) => {
                    node.status = AgentStatus::Succeeded;
                    node.result = completion.summary.clone();
                    supervisor.registry().mark_terminal(
                        node.id,
                        AgentStatus::Succeeded,
                        completion.summary.clone(),
                        false,
                    );
                }
                Err(OrchestratorError::Cancelled | OrchestratorError::BudgetExhausted) => {
                    node.status = AgentStatus::Cancelled;
                    if node.parent_id.is_some() {
                        node.result = format!("已取消。\n工作副本：{recovery_path}");
                    }
                    supervisor.registry().mark_terminal(
                        node.id,
                        AgentStatus::Cancelled,
                        node.result.clone(),
                        false,
                    );
                }
                Err(e) => {
                    node.status = AgentStatus::Failed;
                    node.result = e.to_string();
                    if node.parent_id.is_some() {
                        node.result.push_str(&format!("\n工作副本：{recovery_path}"));
                    }
                    supervisor.registry().mark_terminal(
                        node.id,
                        AgentStatus::Failed,
                        node.result.clone(),
                        false,
                    );
                }
            }

            let _ = self
                .runner
                .store
                .update_actor_runtime_status(self.task, node.id, node.status)
                .await;

            if is_root && result.is_ok() {
                supervisor.registry().touch(node.id, node.status);
                self.emit(node.id, EventKind::AgentChanged { node }, None)
                    .await?;
            } else {
                self.save_node(&node).await?;
            }

            result
        })
    }

    /// Spawn a child `AgentActor` asynchronously on `TaskSupervisor` and notify parent's
    /// mailbox upon completion, failure, panic, or cancellation (never on `PausedForUpdate`).
    pub(super) fn spawn_child_actor(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
        parent_id: AgentId,
        spawn: ActorSpawn,
    ) {
        let run = Arc::clone(self);
        let sup = Arc::clone(supervisor);
        let child_id = spawn.node.id;
        let child_title = spawn.node.title.clone();
        let has_worktree = spawn.worktree.is_some();
        let recovery_path = spawn.workspace.display().to_string();
        let discovery_cleanup = spawn.discovery.clone();
        supervisor.spawn_child(async move {
            let joined = tokio::spawn(run.clone().run_actor(sup.clone(), spawn)).await;
            if let Some(discovery) = discovery_cleanup {
                discovery.release_peer().await;
            }
            let outcome = match joined {
                Ok(res) => res,
                Err(join_err) => {
                    let message = format!("子任务执行异常中止: {join_err}");
                    sup.registry().mark_terminal(
                        child_id,
                        AgentStatus::Failed,
                        message.clone(),
                        false,
                    );
                    if let Ok(mut node) = run.runner.store.agent(run.task, child_id).await {
                        node.status = AgentStatus::Failed;
                        node.result = format!("{message}\n工作副本：{recovery_path}");
                        let _ = run.save_node(&node).await;
                    }
                    let _ = run
                        .runner
                        .store
                        .update_actor_runtime_status(run.task, child_id, AgentStatus::Failed)
                        .await;
                    let _ = run
                        .runner
                        .store
                        .interrupt_role_deliveries(run.task, child_id)
                        .await;
                    let event = ActorEvent::ChildFailed {
                        child_id,
                        title: child_title,
                        error: message,
                        workspace_retained: has_worktree,
                    };
                    let _ = run
                        .runner
                        .store
                        .enqueue_actor_event(run.task, parent_id, &event)
                        .await;
                    return;
                }
            };
            match outcome {
                Ok(completion) => {
                    sup.registry()
                        .set_completed_revision(child_id, completion.revision);
                    let mut summary = completion.summary;
                    if !completion.passed_branch_checks.is_empty() {
                        summary.push_str(&format!(
                            "\n分支副本检查已通过（退出码 0，合入前）：{}",
                            completion.passed_branch_checks.join(", ")
                        ));
                    }
                    let event = ActorEvent::ChildCompleted {
                        child_id,
                        title: child_title,
                        summary,
                        merge_report: None,
                        workspace_retained: has_worktree,
                    };
                    let _ = run
                        .runner
                        .store
                        .enqueue_actor_event(run.task, parent_id, &event)
                        .await;
                }
                Err(OrchestratorError::PausedForUpdate) => {
                    // Graceful drain: leave child worktree & actor_runtime_state intact for hot resume.
                }
                Err(OrchestratorError::Cancelled) => {
                    let _ = run
                        .runner
                        .store
                        .interrupt_role_deliveries(run.task, child_id)
                        .await;
                    // Preserve the cancelled child's isolated worktree on disk (parent workspace
                    // remains untouched) so unmerged edits can be inspected or discarded via agent_merge.
                    let event = ActorEvent::ChildCancelled {
                        child_id,
                        title: child_title,
                    };
                    let _ = run
                        .runner
                        .store
                        .enqueue_actor_event(run.task, parent_id, &event)
                        .await;
                }
                Err(err) => {
                    let _ = run
                        .runner
                        .store
                        .interrupt_role_deliveries(run.task, child_id)
                        .await;
                    let event = ActorEvent::ChildFailed {
                        child_id,
                        title: child_title,
                        error: err.to_string(),
                        workspace_retained: has_worktree,
                    };
                    let _ = run
                        .runner
                        .store
                        .enqueue_actor_event(run.task, parent_id, &event)
                        .await;
                }
            }
        });
    }

    /// Re-attach persisted child actors and retained worktrees when resuming a task graph
    /// (after graceful `DrainForUpdate`, Retry, or Resume).
    pub(super) async fn restore_persisted_children(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
    ) -> Result<()> {
        let records = self.runner.store.actor_runtime_states(self.task).await?;
        for record in records {
            if record.agent_id == self.root {
                continue;
            }
            let Some(parent_id) = record.parent_id else {
                continue;
            };
            let Ok(node) = self.runner.store.agent(self.task, record.agent_id).await else {
                continue;
            };
            let worktree: Option<ChildWorktreeMeta> = record
                .worktree_meta
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok());

            if matches!(
                record.status,
                AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
            ) && matches!(
                node.status,
                AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
            ) {
                let workspace = worktree
                    .as_ref()
                    .filter(|wt| wt.exists())
                    .map(|wt| wt.child_path().to_path_buf())
                    .filter(|p| p.is_dir())
                    .or_else(|| record.workspace_path.is_dir().then(|| record.workspace_path.clone()));
                let Some(workspace) = workspace else {
                    continue;
                };
                self.spawn_child_actor(
                    supervisor,
                    parent_id,
                    ActorSpawn {
                        node,
                        workspace,
                        discovery: None,
                        worktree,
                        auto_merge: record.auto_merge,
                    },
                );
            } else if let Some(wt) = worktree.filter(|wt| wt.exists()) {
                // Terminal child with retained unmerged/conflicted worktree: register in
                // registry so parent can inspect via agent_status and merge/discard via agent_merge.
                let _ = supervisor.registry().register(
                    ActorRegistration {
                        id: node.id,
                        parent_id: Some(parent_id),
                        title: node.title.clone(),
                        role: node.role,
                        worktree: Some(wt),
                        auto_merge: record.auto_merge,
                    },
                    supervisor.root_cancel(),
                );
                supervisor.registry().mark_terminal(
                    node.id,
                    record.status,
                    node.result.clone(),
                    false,
                );
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn actor_loop(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
        node: &mut AgentNode,
        workspace: PathBuf,
        workspace_lock: &WorkspaceLock,
        stop: &CancellationToken,
        mailbox: &mut ActorMailbox,
        discovery: Option<Arc<Discovery>>,
    ) -> Result<ReviewedCompletion> {
        let mut binding = self.wait_model(Some(stop), self.node_binding(node)).await?;
        let is_root = node.id == self.root;
        let followup = self
            .root_followup
            .as_ref()
            .filter(|_| node.parent_id.is_none());
        let goal = followup.map_or(&node.instruction, |(original, _)| original);
        let stored_control = self
            .runner
            .store
            .context_state::<ExecutionControl>(self.task, node.id, "execution")
            .await?;
        let artifact_staging = self.runner.store.artifact_staging(self.task, self.round.id);
        let interrupted = stored_control
            .as_ref()
            .and_then(ExecutionControl::interrupted_effects);
        let had_checks = stored_control
            .as_ref()
            .is_some_and(|control| control.review.receipt_revision.is_some());
        let same_assignment = stored_control.as_ref().is_some_and(|control| {
            control.round == self.round.id && (is_root || control.assignment == node.instruction)
        });
        let mut control = if same_assignment {
            stored_control.expect("existing assignment")
        } else {
            let mut control = ExecutionControl::new(self.round.id, node);
            if is_root {
                control.interrupted_notice_seq =
                    self.runner.store.latest_user_message(self.task).await?;
                if self.previous_status == Some(TaskStatus::Succeeded) {
                    control.review.dod = Verification::default();
                }
            }
            control
        };

        let client = binding
            .client
            .execution_session()
            .unwrap_or_else(|| binding.client.clone());
        let limits = self.model_limits(node, &binding.model).await;
        let mut executor = Executor::new(
            self.runner
                .scoped_client(self.task, node, client, self.allowance.clone(), limits),
            binding.model.clone(),
            workspace.clone(),
            goal.clone(),
            control
                .review
                .dod
                .criteria
                .iter()
                .cloned()
                .chain(control.review.dod.checks.iter().map(|check| {
                    format!(
                        "Assigned verification (decide how to verify safely before delivery): {check}"
                    )
                }))
                .collect(),
        )
        .with_context(self.runner.config.context.clone())
        .with_tools(self.runner.tools.clone())
        .with_agent(node.id)
        .with_durable_context(self.runner.store.clone(), self.task, node.id);
        executor.model_limits = limits;
        executor.set_critique_client(binding.client.clone());
        if let Some(roles) = self.runner.config.roles.dynamic_models() {
            executor.configure_prompt(&roles.settings);
        }
        if node.parent_id.is_some() {
            let ids = self
                .runner
                .store
                .context_state(self.task, node.id, "inherited-activity")
                .await?
                .unwrap_or_default();
            executor.inherit_activity(ids);
        }
        executor = executor.with_role(node.role).with_conversations();
        if self.memory_enabled().await {
            executor.enable_memory();
        }
        let request_title = is_root
            && !self.is_recovery
            && self.previous_status.is_none_or(|s| s == TaskStatus::Succeeded);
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

        let can_share = !has_saved && (self.allowance.is_none() || binding.client.agent().is_none());
        if let Some(shared) = discovery {
            if can_share {
                let mut updating = supervisor.updating();
                self.wait_model(
                    Some(stop),
                    Box::pin(shared.join(self, node, &binding, &mut executor, stop, &mut updating)),
                )
                .await?;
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
                executor.continue_from_state(format!(
                    "Current assignment (continue the same role, not a new role): {}\nCurrent verification: {}\nPrior outcome: {}",
                    node.instruction,
                    serde_json::to_string(&node.verification).unwrap_or_default(),
                    node.result,
                ));
            }
        } else if let Some((_, context)) = followup {
            executor = executor.with_followup(context.clone());
        }

        if is_root {
            if let Some(need) = &self.root_need {
                executor.set_root_need(need);
            } else if followup.is_some() {
                executor.ensure_assignment_need(goal);
            }
        } else {
            executor.set_assignment_need(node.instruction.clone());
        }
        if self.all_roles {
            executor.append_context(format!(
                "The user selected {} with reasoning effort {} for all roles in this task. Omit model and reasoning overrides when delegating.",
                binding.model.id,
                binding.model.effort.as_str()
            ));
        }
        if is_root && !has_saved {
            executor.append_context(format!("Current task_id: {}", self.task));
        } else if !is_root && !has_saved {
            if let Some(lang) = self
                .runner
                .store
                .preferred_user_language(self.task, &[])
                .await?
            {
                executor.append_context(format!(
                    "Preferred user language: {lang}. Use this language for all natural-language communication across roles and tools (preserving exact paths, symbols, commands and quotes)."
                ));
            }
        }
        if is_root {
            executor.configure_visual_tool(
                binding.client.clone(),
                artifact_staging.clone(),
                !same_assignment,
                self.allowance.is_some(),
            );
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
                control.review.acceptance_checks = self
                    .runner
                    .store
                    .context_state(self.task, node.id, crate::store::CHECK_STREAM)
                    .await?
                    .unwrap_or_default();
                if control.review.acceptance_checks.is_empty() {
                    control.review.receipt_revision = None;
                }
            } else {
                executor.stage_checks(&[]);
            }
        }
        if let Some(interrupted) = interrupted {
            let children = self
                .runner
                .store
                .agents(self.task)
                .await?
                .into_iter()
                .filter(|child| child.parent_id == Some(node.id))
                .collect::<Vec<_>>();
            executor.append_context(format!(
                "Interrupted action (historical data): {interrupted}. No completed result was saved. Verify the actual outcome; do not replay a potentially completed action. Existing direct children: {}. Continue unfinished child work with resume_agent and the original role ID, rather than creating duplicate children.",
                serde_json::to_string(&children).unwrap_or_default()
            ));
            control.review.clear_proposal();
            control.review.acceptance_checks.clear();
            control.review.receipt_revision = None;
            executor.stage_checks(&[]);
        }
        control.pending_effects.clear();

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
        let mut title = if is_root {
            self.runner
                .store
                .task_title(self.task)
                .await
                .unwrap_or_else(|error| {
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
        let mut project_peers = crate::project_peers::ProjectPeers::default();
        let mut deferred_worktree_cleanup: Option<Option<crate::worktree::IntegrationOutcome>> =
            None;
        let mut latest_user_message_id: Option<Uuid> = None;
        let mut enter_idle_now = false;

        let result = async {
            loop {
                self.check_budget().await?;
                self.check_request_admission()?;
                if stop.is_cancelled() {
                    return Err(OrchestratorError::Cancelled);
                }

                // If previous step requested natural Idle and active direct children exist,
                // suspend cleanly on mailbox.wait_event() with zero token consumption.
                if enter_idle_now {
                    enter_idle_now = false;
                    let active_children = supervisor.registry().active_direct_children(node.id);
                    if !active_children.is_empty() {
                        node.status = AgentStatus::Idle;
                        supervisor.registry().set_status(node.id, AgentStatus::Idle);
                        self.save_node(node).await?;
                        let _ = self
                            .runner
                            .store
                            .update_actor_runtime_status(self.task, node.id, AgentStatus::Idle)
                            .await;
                        executor.checkpoint(Some(&control), None).await?;

                        let woken = mailbox.wait_event().await?;
                        node.status = AgentStatus::Running;
                        supervisor.registry().touch(node.id, AgentStatus::Running);
                        self.save_node(node).await?;
                        let _ = self
                            .runner
                            .store
                            .update_actor_runtime_status(self.task, node.id, AgentStatus::Running)
                            .await;
                        self.fold_mailbox_events(
                            supervisor,
                            node,
                            &mut binding,
                            &mut executor,
                            &mut control,
                            &artifact_staging,
                            workspace_lock,
                            woken,
                            &mut latest_user_message_id,
                        )
                        .await?;
                        executor.checkpoint(Some(&control), None).await?;
                    }
                }

                // Drain all ready mailbox events (strictly P0 -> P1 -> P2) before every decision.
                let ready = mailbox.drain_ready().await?;
                if !ready.is_empty() {
                    self.fold_mailbox_events(
                        supervisor,
                        node,
                        &mut binding,
                        &mut executor,
                        &mut control,
                        &artifact_staging,
                        workspace_lock,
                        ready,
                        &mut latest_user_message_id,
                    )
                    .await?;
                }

                if is_root {
                    self.apply_armed_model_switch(
                        node,
                        Some(&mut binding),
                        &mut executor,
                        &artifact_staging,
                    )
                    .await?;
                    binding.model = executor.model().clone();
                }

                let (completion, user_seq) =
                    if let Some((summary, user_seq)) = control.review.proposal.clone() {
                        (Some(summary), user_seq)
                    } else {
                        if node.status != AgentStatus::Running {
                            node.status = AgentStatus::Running;
                            supervisor.registry().touch(node.id, AgentStatus::Running);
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
                                    memory
                                        .prepare_live_reflection(self.task, node, observations)
                                        .await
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
                        let decision = self
                            .wait_model(Some(stop), async {
                                if let Some(parent) = node.parent_id {
                                    match project_peers
                                        .team_update(&self.runner.store, self.task, node.id, parent)
                                        .await
                                    {
                                        Ok(Some(message)) => executor.append_context(message),
                                        Ok(None) => {}
                                        Err(error) => {
                                            tracing::warn!(%error, "could not read current task members")
                                        }
                                    }
                                }
                                match project_peers.snapshot(&self.runner.store, self.task).await {
                                    Ok(snapshot) => executor.update_project_peers(snapshot),
                                    Err(error) => {
                                        tracing::warn!(%error, "could not read project peers")
                                    }
                                }
                                self.check_request_admission()?;
                                executor.task_tokens_left = self.runner.config.budget.max_tokens;
                                if let Some(left) = &mut executor.task_tokens_left {
                                    *left =
                                        left.saturating_sub(self.usage.lock().await.tokens_used);
                                }
                                Ok(executor
                                    .decide_step(
                                        reflection
                                            .as_ref()
                                            .map(|r| r as &dyn crate::executor::StepExtension),
                                    )
                                    .await)
                            })
                            .await;
                        let (plan, changes) = match decision {
                            Ok(Ok(result)) => result,
                            Ok(Err(error)) => {
                                let tokens = executor.take_usage();
                                self.charge(tokens, 0).await?;
                                self.role_event(
                                    node,
                                    &binding.model,
                                    RoleStatus::Failed,
                                    error.to_string(),
                                    tokens,
                                )
                                .await?;
                                if matches!(
                                    error,
                                    crate::executor::ExecutorError::Llm(
                                        crate::llm::LlmError::TaskBudget { .. }
                                    )
                                ) {
                                    return Err(OrchestratorError::Blocked(error.to_string()));
                                }
                                return Err(RoleError::new(error.to_string()).into());
                            }
                            Err(error) => {
                                self.charge_interrupted(
                                    node,
                                    &binding.model,
                                    executor.take_usage(),
                                    0,
                                    &error,
                                )
                                .await?;
                                return Err(error);
                            }
                        };

                        supervisor.registry().touch(node.id, AgentStatus::Running);
                        let (completion, should_idle) = Box::pin(self.execute_actor_plan(
                            supervisor,
                            node,
                            &binding,
                            &mut executor,
                            plan,
                            &mut control,
                            &conversations,
                            workspace_lock,
                            stop,
                            mailbox,
                            user_seq,
                            &mut latest_user_message_id,
                        ))
                        .await?;
                        if should_idle {
                            enter_idle_now = true;
                        }

                        let explicit_title = executor.take_task_title();
                        let published_title = executor.take_published_autonomous_title();
                        let title_candidate = explicit_title.or_else(|| {
                            (is_autonomous_cycle && followup.is_none() && title.is_none())
                                .then_some(published_title)
                                .flatten()
                        });
                        if let Some(candidate) = title_candidate {
                            if title.as_ref() != Some(&candidate) {
                                match self
                                    .emit(
                                        node.id,
                                        EventKind::TaskTitleChanged {
                                            title: candidate.clone(),
                                        },
                                        None,
                                    )
                                    .await
                                {
                                    Ok(_) => title = Some(candidate),
                                    Err(error) => {
                                        tracing::warn!(%error, "could not save task title")
                                    }
                                }
                            }
                        }
                        if let (Some(memory), Some(checkpoint), Some(changes)) =
                            (&self.runner.memory, reflection, changes)
                        {
                            if let Err(error) = memory
                                .queue_live_reflection(self.task, checkpoint, changes)
                                .await
                            {
                                tracing::warn!(%error, "could not queue live reflection");
                            }
                        }
                        (completion, user_seq)
                    };

                if let Some(mut summary) = completion {
                    if executor.last_step_blocked() {
                        executor.clear_preview();
                        if is_root {
                            let trimmed = summary.trim();
                            let concise = summarize_pause_reason(trimmed);
                            if !trimmed.is_empty() && (trimmed.contains('\n') || trimmed != concise) {
                                if let Err(error) = self
                                    .runner
                                    .store
                                    .publish_blocked_explanation(
                                        self.task,
                                        node.id,
                                        trimmed,
                                    )
                                    .await
                                {
                                    tracing::warn!(
                                        %error,
                                        "could not publish detailed blocked explanation"
                                    );
                                }
                            }
                            return Err(OrchestratorError::Blocked(concise));
                        }
                        return Err(OrchestratorError::Blocked(summary));
                    }

                    // Active direct delegated children block premature done/deliver via an
                    // objective non-blocking tool error (never synchronously wait!).
                    // Note: independent background `owned_tasks` NEVER block done.
                    let active_children = supervisor.registry().active_direct_children(node.id);
                    if !active_children.is_empty() {
                        executor.clear_preview();
                        control.review.clear_proposal();
                        let list = active_children
                            .iter()
                            .map(|(id, title, status)| {
                                format!("- {title} ({id}) [{status:?}]")
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        let msg = format!(
                            "Cannot finish with done/deliver while direct delegated child agents are still active:\n{list}\nContinue working in parallel, call agent_status/agent_send/agent_cancel to manage them, or call idle (or send a plain reply) to wait asynchronously."
                        );
                        executor.append_context(msg);
                        executor.checkpoint(Some(&control), None).await?;
                        continue;
                    }

                    if is_root {
                        let interrupted = self
                            .runner
                            .store
                            .interrupted_members(self.task, node.id, control.interrupted_notice_seq)
                            .await?;
                        if !interrupted.is_empty() {
                            if let Some(max_seq) =
                                interrupted.iter().map(|(_, seq)| *seq as u64).max()
                            {
                                control.interrupted_notice_seq =
                                    control.interrupted_notice_seq.max(max_seq);
                            }
                            let list = interrupted
                                .iter()
                                .map(|(role, _)| role.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            executor.clear_preview();
                            control.review.clear_proposal();
                            executor.append_context(format!(
                                "Note: one or more delegated child agents ({list}) exited without completing or merging user requests addressed directly to them. Verify whether follow-up action or a brief note to the user is needed before finishing."
                            ));
                            executor.checkpoint(Some(&control), None).await?;
                            continue;
                        }
                    }

                    // Independent background `owned_tasks` NEVER block done; append informational note only.
                    let owner = TaskOwner {
                        task_id: self.task,
                        agent_id: node.id,
                    };
                    let mut active_owned: Vec<TaskId> = self
                        .runner
                        .store
                        .owned_tasks(owner)
                        .await?
                        .into_iter()
                        .filter(|child| {
                            matches!(child.status, TaskStatus::Pending | TaskStatus::Running)
                        })
                        .map(|child| child.id)
                        .collect();
                    if is_root {
                        for id in self
                            .runner
                            .store
                            .task_subtree(self.task)
                            .await?
                            .into_iter()
                            .filter(|id| *id != self.task)
                        {
                            if active_owned.contains(&id) {
                                continue;
                            }
                            let (child, _) = self.runner.store.get_task(id).await?;
                            if matches!(child.status, TaskStatus::Pending | TaskStatus::Running) {
                                active_owned.push(child.id);
                            }
                        }
                    }
                    if !active_owned.is_empty() {
                        let mut labels = Vec::with_capacity(active_owned.len());
                        for child_id in &active_owned {
                            let child_title =
                                self.runner.store.task_title(*child_id).await.ok().flatten();
                            let label = child_title
                                .filter(|t| !t.trim().is_empty())
                                .unwrap_or_else(|| child_id.to_string());
                            labels.push(format!("[{label}](polaris://conversation/{child_id})"));
                        }
                        if !summary.is_empty() {
                            summary.push_str("\n\n");
                        }
                        summary.push_str(&format!(
                            "> 后台独立子任务仍在运行（非阻塞）：{}。",
                            labels.join("、")
                        ));
                    }

                    let answer_status = if executor.preserves_previous_outcome() && is_root {
                        self.previous_status
                    } else {
                        None
                    };

                    control.review.proposal = Some((summary.clone(), user_seq));
                    let review_verification = control.review.verification(answer_status.is_some());
                    if !review_verification.checks.is_empty() {
                        executor.track_workspace().await?;
                    }
                    let reviewed_tree = self
                        .active_worktree
                        .as_ref()
                        .filter(|_| is_root && answer_status.is_none());
                    let approval = if let Some(wt) = reviewed_tree {
                        Some(
                            crate::worktree::WorktreeApproval::capture(wt)
                                .await
                                .map_err(|error| OrchestratorError::Blocked(error.to_string()))?,
                        )
                    } else {
                        None
                    };
                    if approval
                        .as_ref()
                        .is_some_and(crate::worktree::WorktreeApproval::dirty)
                        && executor
                            .commit_message()
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                            .is_none()
                    {
                        executor.clear_preview();
                        executor.inject_intervention(
                            "This isolated worktree has uncommitted Git changes that Polaris will commit during integration, so done/deliver requires a non-empty commit_message (separate from task_title). Follow any recalled user commit guidelines (or check recall / recent repository commit style if needed), then submit done/deliver again with commit_message.".into(),
                        );
                        control.review.clear_proposal();
                        executor.checkpoint(Some(&control), None).await?;
                        continue;
                    }
                    let evidence = executor.workspace_evidence().await?;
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
                    } else {
                        Vec::new()
                    };

                    let workspace_fingerprint = evidence.as_ref().map(|e| e.fingerprint);
                    control
                        .review
                        .retain_current_checks(&mut executor, workspace_fingerprint, user_seq);
                    if node.parent_id.is_none() && !control.review.acceptance_checks.is_empty() {
                        *self.last_verification.lock().await =
                            Some(crate::verification::VerificationOutcome::from_checks(
                                &control.review.acceptance_checks,
                                review_verification.criteria.clone(),
                            ));
                    }

                    if stop.is_cancelled() {
                        executor.clear_preview();
                        return Err(OrchestratorError::Cancelled);
                    }
                    if self.request_revision(node).await? != user_seq {
                        executor.clear_preview();
                        control.review.clear_proposal();
                        executor.checkpoint(Some(&control), None).await?;
                        continue;
                    }

                    let mut integrated_worktree: Option<crate::worktree::IntegrationOutcome> = None;
                    if let (Some(wt), Some(mut revision)) = (reviewed_tree, approval) {
                        let subject = executor
                            .commit_message()
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                            .unwrap_or("");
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
                                let branch_desc = target_branch.as_deref().unwrap_or("HEAD");
                                let files_desc = conflicting_files.join(", ");
                                let reason = format!(
                                    "自动线性合入主线失败（rebase 冲突）：主分支 `{branch_desc}` 已推进至 {}，冲突文件：{files_desc}。已自动中止 rebase，主工作区未被修改，你的临时工作区保持完整。请在当前 worktree 中基于最新主线（`git rebase {}`）解决冲突、重新验证后再提交完成。\n详情：{detail}",
                                    &main_head[..main_head.len().min(7)],
                                    &main_head[..main_head.len().min(7)],
                                );
                                executor.clear_preview();
                                control.review.clear_proposal();
                                executor.inject_intervention(reason);
                                executor.checkpoint(Some(&control), None).await?;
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
                                    signing_required: retry
                                        == crate::worktree::IntegrationRetry::SigningRequired,
                                    files,
                                    detail: detail.clone(),
                                    user_seq,
                                    role_id: node.id,
                                    summary: summary.clone(),
                                    artifacts: artifacts
                                        .iter()
                                        .map(|a| a.reference.clone())
                                        .collect(),
                                    queued_at: chrono::Utc::now(),
                                };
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
                        || self
                            .runner
                            .store
                            .finish_reviewed_chat(
                                self.task,
                                user_seq,
                                node.id,
                                &summary,
                                answer_status,
                                &artifacts,
                            )
                            .await?
                    {
                        if node.parent_id.is_none() && self.active_worktree.is_some() {
                            if let Some(outcome) = integrated_worktree {
                                deferred_worktree_cleanup = Some(Some(outcome));
                            } else if answer_status == Some(TaskStatus::Succeeded) {
                                deferred_worktree_cleanup = Some(None);
                            }
                        }
                        executor.clear_preview();
                        let passed_branch_checks = if node.parent_id.is_some() {
                            let mut checks = Vec::new();
                            for check in &control.review.acceptance_checks {
                                if check.exit_code == 0
                                    && control.review.dod.checks.contains(&check.command)
                                    && !checks.contains(&check.command)
                                {
                                    checks.push(check.command.clone());
                                }
                            }
                            checks
                        } else {
                            Vec::new()
                        };
                        return Ok(ReviewedCompletion {
                            summary,
                            revision: user_seq,
                            preserved_status: answer_status,
                            passed_branch_checks,
                        });
                    }
                    executor.clear_preview();
                    control.review.clear_proposal();
                    executor.checkpoint(Some(&control), None).await?;
                    continue;
                }
            }
        }
        .await;

        let stop_reason = match &result {
            Ok(_) => "completed",
            Err(OrchestratorError::PausedForUpdate) => "paused_for_update",
            Err(OrchestratorError::Cancelled) => "cancelled",
            Err(OrchestratorError::BudgetExhausted) => "budget_exhausted",
            Err(OrchestratorError::Blocked(_)) => "blocked",
            Err(OrchestratorError::AwaitingWorktreeIntegration(_)) => {
                "awaiting_worktree_integration"
            }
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
        if let (Some(wt), Some(cleanup)) = (self.active_worktree.as_ref(), deferred_worktree_cleanup)
        {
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

    #[allow(clippy::too_many_arguments)]
    async fn fold_mailbox_events(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
        node: &mut AgentNode,
        binding: &mut RoleClient,
        executor: &mut Executor,
        control: &mut ExecutionControl,
        artifact_staging: &std::path::Path,
        workspace_lock: &WorkspaceLock,
        events: Vec<ActorEvent>,
        latest_user_message_id: &mut Option<Uuid>,
    ) -> Result<()> {
        for event in events {
            match event {
                ActorEvent::Cancel => return Err(OrchestratorError::Cancelled),
                ActorEvent::DrainForUpdate => return Err(OrchestratorError::PausedForUpdate),
                ActorEvent::BudgetExhausted => return Err(OrchestratorError::BudgetExhausted),
                ActorEvent::UserMessage { message_id, .. } => {
                    *latest_user_message_id = Some(message_id);
                    // User chat messages are persisted in `chat_messages` and injected
                    // cleanly with full quotes & images via `TurnPipeline::prepare_guidance`.
                }
                ActorEvent::ModelSwitchArmed => {
                    if node.id == self.root {
                        self.apply_armed_model_switch(
                            node,
                            Some(binding),
                            executor,
                            artifact_staging,
                        )
                        .await?;
                        binding.model = executor.model().clone();
                    }
                }
                ActorEvent::ParentDirective { from, content } => {
                    executor.append_context(format!(
                        "[Parent directive from {from}]\n{content}"
                    ));
                }
                ActorEvent::PeerMessage { .. } => {
                    // Persisted in `chat_messages` and delivered through `prepare_guidance`.
                }
                ActorEvent::ChildCompleted {
                    child_id,
                    title,
                    summary,
                    merge_report,
                    workspace_retained,
                } => {
                    let mut final_report = merge_report;
                    if final_report.is_none() {
                        if let Some(child_info) = supervisor.registry().get(child_id) {
                            if child_info.auto_merge {
                                if let Some(meta) = child_info.worktree {
                                    if let Some(wt) = ChildWorktree::from_meta(meta) {
                                        let report = wt
                                            .merge_into_parent(workspace_lock)
                                            .await
                                            .map_err(OrchestratorError::Workspace)?;
                                        self.record_merge_report(
                                            supervisor,
                                            node.id,
                                            child_id,
                                            &report,
                                            executor,
                                            control,
                                        )
                                        .await?;
                                        final_report = Some(report);
                                    }
                                }
                            }
                        }
                    }
                    let merge_text = match &final_report {
                        Some(MergeReport::Merged { changed_files }) => format!(
                            "Auto-merge succeeded. Changed files: {}",
                            changed_files.join(", ")
                        ),
                        Some(MergeReport::CleanNoChanges) => {
                            "Auto-merge succeeded (no file changes).".into()
                        }
                        Some(MergeReport::Conflicted {
                            conflict_files,
                            child_worktree_path,
                        }) => format!(
                            "Auto-merge CONFLICTED (parent workspace untouched). Conflicting files: {}. Retained child worktree: {}. Inspect or resolve, then call agent_merge(agent_id=\"{child_id}\", action=\"merge\"|\"discard\").",
                            conflict_files.join(", "),
                            child_worktree_path.display()
                        ),
                        Some(MergeReport::Discarded) => "Child worktree discarded.".into(),
                        None if workspace_retained => format!(
                            "Worktree retained (auto_merge=false). Call agent_merge(agent_id=\"{child_id}\", action=\"merge\"|\"discard\") when ready."
                        ),
                        None => "Completed.".into(),
                    };
                    executor.append_context(format!(
                        "[Child completed] {title} ({child_id})\nMerge status: {merge_text}\nSummary:\n{summary}"
                    ));
                }
                ActorEvent::ChildFailed {
                    child_id,
                    title,
                    error,
                    workspace_retained,
                } => {
                    let note = if workspace_retained {
                        format!(
                            " Worktree retained; call agent_merge(agent_id=\"{child_id}\", action=\"discard\") or resume with resume_agent."
                        )
                    } else {
                        String::new()
                    };
                    executor.append_context(format!(
                        "[Child failed] {title} ({child_id})\nError: {error}{note}"
                    ));
                }
                ActorEvent::ChildCancelled { child_id, title } => {
                    executor.append_context(format!(
                        "[Child cancelled] {title} ({child_id}) stopped."
                    ));
                }
                ActorEvent::ChildMessage {
                    child_id,
                    title,
                    content,
                } => {
                    executor.append_context(format!(
                        "[Message from child {title} ({child_id})]\n{content}"
                    ));
                }
                ActorEvent::ChildQuiet {
                    child_id,
                    title,
                    quiet_secs,
                } => {
                    executor.append_context(format!(
                        "[Child quiet notice] {title} ({child_id}) has been quiet for {quiet_secs}s. Use agent_status, agent_send, or agent_cancel if needed."
                    ));
                }
                ActorEvent::OwnedTaskSettled {
                    owned_task_id,
                    status,
                    summary,
                } => {
                    executor.append_context(format!(
                        "[Owned task settled] {owned_task_id} finished with status {status:?}.\nSummary:\n{summary}"
                    ));
                }
            }
        }
        Ok(())
    }

    async fn record_merge_report(
        &self,
        supervisor: &Arc<TaskSupervisor>,
        parent_id: AgentId,
        child_id: AgentId,
        report: &MergeReport,
        executor: &mut Executor,
        control: &mut ExecutionControl,
    ) -> Result<()> {
        let (merged, conflict_files, clear_worktree, changed) = match report {
            MergeReport::Merged { changed_files } => {
                (true, Vec::new(), true, !changed_files.is_empty())
            }
            MergeReport::CleanNoChanges => (true, Vec::new(), true, false),
            MergeReport::Conflicted { conflict_files, .. } => {
                (false, conflict_files.clone(), false, false)
            }
            MergeReport::Discarded => (false, Vec::new(), true, false),
        };
        supervisor
            .registry()
            .set_merge_outcome(child_id, report.clone(), clear_worktree);
        if clear_worktree {
            let _ = self
                .runner
                .store
                .clear_actor_worktree_meta(self.task, child_id)
                .await;
        }
        self.emit(
            parent_id,
            EventKind::ChildMerged {
                child_id,
                merged,
                conflict_files,
            },
            None,
        )
        .await?;
        if merged {
            executor.note_child_merged(changed);
            let through = supervisor
                .registry()
                .get(child_id)
                .map(|a| a.completed_revision)
                .unwrap_or(0);
            if through > 0 {
                self.runner
                    .store
                    .complete_role_deliveries(self.task, child_id, through)
                    .await?;
            }
        } else if matches!(report, MergeReport::Discarded) {
            self.runner
                .store
                .interrupt_role_deliveries(self.task, child_id)
                .await?;
        }
        if changed && !control.review.requested.checks.is_empty() {
            let checks = &mut control.review.acceptance_checks;
            let before = checks.len();
            checks.retain(|r| !control.review.requested.checks.contains(&r.command));
            if checks.len() != before {
                if checks.is_empty() {
                    control.review.receipt_revision = None;
                }
                executor.stage_checks(checks);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_actor_plan(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
        node: &AgentNode,
        binding: &RoleClient,
        executor: &mut Executor,
        plan: crate::executor::OperationPlan,
        control: &mut ExecutionControl,
        conversations: &crate::conversations::ConversationAccess<'_>,
        workspace_lock: &WorkspaceLock,
        stop: &CancellationToken,
        mailbox: &ActorMailbox,
        user_seq: u64,
        latest_user_message_id: &mut Option<Uuid>,
    ) -> Result<(Option<String>, bool)> {
        let lookup = plan.is_lookup();
        let mut usage = TokenUsage::default();

        // Step-boundary P1 preemption: if a user message arrived while deciding and the plan
        // is not already a user-facing reply/update/terminal action, defer it immediately.
        let deferrable_for_p1 = node.id == self.root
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
        if deferrable_for_p1
            && (mailbox.has_p1().await
                || self
                    .runner
                    .store
                    .has_unseen_user_message_after(self.task, node.id, user_seq)
                    .await?)
        {
            if let Err(error) = executor.settle_pending_stream().await {
                usage.add(executor.take_usage());
                self.charge(usage, 0).await?;
                let model = executor.model().clone();
                self.role_event(node, &model, RoleStatus::Failed, error.to_string(), usage)
                    .await?;
                return Err(RoleError::new(error.to_string()).into());
            }
            usage.add(executor.take_usage());
            if usage.total() > 0 {
                self.charge(usage, 0).await?;
            }
            executor.clear_preview();
            executor.defer_unexecuted_plan(
                "Skipped before execution because a new user message arrived while you were deciding. Prioritize replying to the user's latest message promptly before resuming other work."
                    .into(),
            );
            executor.checkpoint(Some(control), None).await?;
            return Ok((None, false));
        }

        if let Some(commentary) = plan.assistant_text.filter(|text| !text.trim().is_empty()) {
            let recipients = node.parent_id.into_iter().collect();
            self.runner
                .store
                .role_message(self.task, node.id, recipients, ChatKind::Reply, commentary, None)
                .await?;
        }

        let count = plan.steps.len();
        let can_mutate = |step: &ExecutorStep| {
            matches!(
                step,
                ExecutorStep::Edit { .. } | ExecutorStep::Replace { .. } | ExecutorStep::Run { .. }
            )
        };
        let last_effect = plan.steps.iter().rposition(can_mutate);
        let mut read_recall = None;

        for (index, step) in plan.steps.into_iter().enumerate() {
            if index > 0 {
                self.check_budget().await?;
                self.check_request_admission()?;
                if mailbox.has_p1().await || self.request_revision(node).await? != user_seq {
                    let notice = if node.id == self.root {
                        "New user message arrived; the unexecuted batch suffix was discarded. Prioritize replying to the user's latest message promptly before continuing."
                    } else {
                        "New addressed guidance arrived; the unexecuted batch suffix was discarded. Reassess using actual receipts."
                    };
                    executor.inject_intervention(notice.into());
                    executor.checkpoint(Some(control), None).await?;
                    return Ok((None, false));
                }
            }
            if can_mutate(&step) {
                if let Some(focus) = read_recall.take() {
                    executor.reconsider_batch_suffix(focus);
                }
            }
            let is_read = matches!(&step, ExecutorStep::Read { .. });
            let read_plan = lookup.then_some(crate::executor::ReadPlan {
                index,
                requested: count,
            });

            let (completion, should_idle, failed) = self
                .execute_actor_operation(
                    supervisor,
                    node,
                    binding,
                    executor,
                    step,
                    read_plan,
                    control,
                    conversations,
                    workspace_lock,
                    stop,
                    user_seq,
                    std::mem::take(&mut usage),
                    latest_user_message_id,
                )
                .await?;
            if should_idle {
                return Ok((None, true));
            }
            if completion.is_some() {
                return Ok((completion, false));
            }
            if failed {
                if index + 1 < count {
                    executor.inject_intervention("A batch operation failed; the remaining operations were not executed. Inspect the receipt before deciding what to do.".into());
                    executor.checkpoint(Some(control), None).await?;
                }
                return Ok((None, false));
            }
            if is_read && last_effect.is_some_and(|last| last > index) {
                if let Some(memory) = &self.runner.memory {
                    if let Some(focus) = executor
                        .preview_batch_read(memory, self.task, node.id)
                        .await
                    {
                        read_recall = Some(focus);
                    }
                }
            }
        }

        if node.id == self.root
            && (mailbox.has_p1().await
                || self
                    .runner
                    .store
                    .has_unseen_user_message_after(self.task, node.id, user_seq)
                    .await?)
        {
            executor.inject_intervention(
                "New user message arrived while the previous operation was running. Prioritize replying to the user's latest message promptly before continuing."
                    .into(),
            );
            executor.checkpoint(Some(control), None).await?;
        }
        Ok((None, false))
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_actor_operation(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
        node: &AgentNode,
        binding: &RoleClient,
        executor: &mut Executor,
        step: ExecutorStep,
        read_plan: Option<crate::executor::ReadPlan>,
        control: &mut ExecutionControl,
        conversations: &crate::conversations::ConversationAccess<'_>,
        workspace_lock: &WorkspaceLock,
        stop: &CancellationToken,
        user_seq: u64,
        mut usage: TokenUsage,
        latest_user_message_id: &mut Option<Uuid>,
    ) -> Result<(Option<String>, bool, bool)> {
        let depth = control.pending_effects.len();
        let model = executor.model().clone();
        let profile = executor.decision_profile();
        usage.add(executor.take_usage());

        if stop.is_cancelled() {
            self.charge_interrupted(node, &model, usage, 0, &OrchestratorError::Cancelled)
                .await?;
            return Err(OrchestratorError::Cancelled);
        }

        // --- Natural Idle: plain text Reply while active direct children are running ---
        if let ExecutorStep::Reply { summary } = &step {
            let active_children = supervisor.registry().active_direct_children(node.id);
            if node.id == self.root && !active_children.is_empty() {
                let reply_to = latest_user_message_id.take();
                let message = ChatMessage {
                    id: Uuid::new_v4(),
                    seq: 0,
                    task_id: self.task,
                    timestamp: chrono::Utc::now(),
                    sender: ChatSender::Role(node.id),
                    recipients: vec![],
                    kind: ChatKind::Reply,
                    content: summary.clone(),
                    tool: None,
                    reply_to,
                    quote: None,
                    images: Vec::new(),
                    private: false,
                    artifacts: Vec::new(),
                    review_status: None,
                    deliveries: vec![],
                };
                let event = executor.record_idle_step(step);
                executor.record_decision(profile, read_plan);
                executor.clear_preview();
                executor
                    .checkpoint(
                        Some(control),
                        Some(crate::chat::ExecutionMessage {
                            message,
                            acquisition: None,
                        }),
                    )
                    .await?;
                self.charge(usage, 1).await?;
                self.role_event(node, &model, RoleStatus::Completed, "已回复并进入空闲等待".into(), usage)
                    .await?;
                self.emit(node.id, event.kind, event.intent).await?;
                return Ok((None, true, false));
            }
        }

        // --- Explicit `idle` primitive ---
        if let ExecutorStep::Idle { .. } = &step {
            let active_children = supervisor.registry().active_direct_children(node.id);
            if active_children.is_empty() {
                let err_text = "No active direct child agents are running; finish with done/deliver or continue working.".to_owned();
                let event = executor.record_orchestration_step(
                    step,
                    err_text.clone(),
                    true,
                    StepEvent {
                        kind: EventKind::ToolCall(ToolCall {
                            tool: "idle".into(),
                            file: None,
                            command: None,
                            lines_changed: None,
                            exit_code: None,
                            timeout: None,
                            error: Some(err_text),
                            required: None,
                        }),
                        intent: Some("idle".into()),
                    },
                );
                executor.record_decision(profile, read_plan);
                executor.checkpoint(Some(control), None).await?;
                self.charge(usage, 1).await?;
                self.role_event(node, &model, RoleStatus::Completed, "无活跃子代理，未进入空闲".into(), usage)
                    .await?;
                self.emit(node.id, event.kind, event.intent).await?;
                return Ok((None, false, false));
            }
            let event = executor.record_idle_step(step);
            executor.record_decision(profile, read_plan);
            executor.clear_preview();
            executor.checkpoint(Some(control), None).await?;
            self.charge(usage, 1).await?;
            self.role_event(node, &model, RoleStatus::Completed, "进入空闲等待事件".into(), usage)
                .await?;
            self.emit(node.id, event.kind, event.intent).await?;
            return Ok((None, true, false));
        }

        // --- Non-blocking asynchronous `delegate` ---
        if let ExecutorStep::Delegate {
            tasks,
            shared_context,
            integration_checks,
            auto_merge,
            intent,
        } = step.clone()
        {
            for check in &integration_checks {
                if !control.review.requested.checks.contains(check) {
                    control.review.requested.checks.push(check.clone());
                }
            }
            let workspace = executor.workspace();
            let (obs_json, is_error) = self
                .spawn_delegation_async(
                    supervisor,
                    node,
                    binding.model.effort.clone(),
                    &workspace,
                    workspace_lock,
                    Delegation {
                        tasks,
                        shared_context,
                        auto_merge,
                    },
                )
                .await?;
            let event = executor.record_orchestration_step(
                step,
                obs_json,
                is_error,
                StepEvent {
                    kind: EventKind::SelfReport {
                        step: 0,
                        current_action: intent.clone(),
                        completed: Vec::new(),
                        blocked: None,
                        self_assessment: Some("spawned children asynchronously".into()),
                    },
                    intent: Some(intent),
                },
            );
            executor.record_decision(profile, read_plan);
            let draft = self.activity_draft(node, executor).await;
            let activity = draft.map(|message| crate::chat::ExecutionMessage {
                message,
                acquisition: None,
            });
            executor.checkpoint(Some(control), activity).await?;
            self.charge(usage, 1).await?;
            self.role_event(node, &model, RoleStatus::Completed, "已异步派生子代理".into(), usage)
                .await?;
            self.emit(node.id, event.kind, event.intent).await?;
            return Ok((None, false, false));
        }

        // --- Non-blocking `agent_send` ---
        if let ExecutorStep::AgentSend {
            recipient,
            content,
            intent,
        } = step.clone()
        {
            let (obs, is_error) = self
                .handle_agent_send(supervisor, node, &recipient, &content)
                .await?;
            let event = executor.record_orchestration_step(
                step,
                obs.clone(),
                is_error,
                StepEvent {
                    kind: EventKind::ToolCall(ToolCall {
                        tool: "agent_send".into(),
                        file: None,
                        command: None,
                        lines_changed: None,
                        exit_code: None,
                        timeout: None,
                        error: is_error.then_some(obs),
                        required: None,
                    }),
                    intent: Some(intent),
                },
            );
            executor.record_decision(profile, read_plan);
            let draft = self.activity_draft(node, executor).await;
            let activity = draft.map(|message| crate::chat::ExecutionMessage {
                message,
                acquisition: None,
            });
            executor.checkpoint(Some(control), activity).await?;
            self.charge(usage, 1).await?;
            self.role_event(node, &model, RoleStatus::Completed, "异步消息投递".into(), usage)
                .await?;
            self.emit(node.id, event.kind, event.intent).await?;
            return Ok((None, false, is_error));
        }

        // --- Non-blocking `agent_cancel` ---
        if let ExecutorStep::AgentCancel {
            agent_id,
            reason,
            intent,
        } = step.clone()
        {
            let cancelled = supervisor.registry().cancel_agent(agent_id, Some(node.id));
            if cancelled {
                self.runner
                    .store
                    .notify_actor_mailbox(self.task, agent_id);
            }
            let obs = json!({
                "agent_id": agent_id,
                "cancelled": cancelled,
                "reason": reason,
            })
            .to_string();
            let is_error = !cancelled;
            let event = executor.record_orchestration_step(
                step,
                obs.clone(),
                is_error,
                StepEvent {
                    kind: EventKind::ToolCall(ToolCall {
                        tool: "agent_cancel".into(),
                        file: None,
                        command: None,
                        lines_changed: None,
                        exit_code: None,
                        timeout: None,
                        error: is_error.then(|| format!("Cannot cancel {agent_id}: not an active direct child")),
                        required: None,
                    }),
                    intent: Some(intent),
                },
            );
            executor.record_decision(profile, read_plan);
            let draft = self.activity_draft(node, executor).await;
            let activity = draft.map(|message| crate::chat::ExecutionMessage {
                message,
                acquisition: None,
            });
            executor.checkpoint(Some(control), activity).await?;
            self.charge(usage, 1).await?;
            self.role_event(node, &model, RoleStatus::Completed, "硬停止子代理".into(), usage)
                .await?;
            self.emit(node.id, event.kind, event.intent).await?;
            return Ok((None, false, false));
        }

        // --- Non-blocking `agent_status` ---
        if let ExecutorStep::AgentStatus { agent_id, intent } = step.clone() {
            let snapshots = supervisor
                .registry()
                .direct_children_snapshots(node.id, agent_id);
            let obs = serde_json::to_string(&snapshots).unwrap_or_else(|_| "[]".into());
            let event = executor.record_orchestration_step(
                step,
                obs,
                false,
                StepEvent {
                    kind: EventKind::ToolCall(ToolCall {
                        tool: "agent_status".into(),
                        file: None,
                        command: None,
                        lines_changed: None,
                        exit_code: None,
                        timeout: None,
                        error: None,
                        required: None,
                    }),
                    intent: Some(intent),
                },
            );
            executor.record_decision(profile, read_plan);
            let draft = self.activity_draft(node, executor).await;
            let activity = draft.map(|message| crate::chat::ExecutionMessage {
                message,
                acquisition: None,
            });
            executor.checkpoint(Some(control), activity).await?;
            self.charge(usage, 1).await?;
            self.role_event(node, &model, RoleStatus::Completed, "查询子代理状态".into(), usage)
                .await?;
            self.emit(node.id, event.kind, event.intent).await?;
            return Ok((None, false, false));
        }

        // --- Non-blocking `agent_merge` ---
        if let ExecutorStep::AgentMerge {
            agent_id,
            action,
            intent,
        } = step.clone()
        {
            let (obs, is_error) = self
                .handle_agent_merge(
                    supervisor,
                    node.id,
                    agent_id,
                    action,
                    workspace_lock,
                    executor,
                    control,
                )
                .await?;
            let event = executor.record_orchestration_step(
                step,
                obs.clone(),
                is_error,
                StepEvent {
                    kind: EventKind::ToolCall(ToolCall {
                        tool: "agent_merge".into(),
                        file: None,
                        command: None,
                        lines_changed: None,
                        exit_code: None,
                        timeout: None,
                        error: is_error.then_some(obs),
                        required: None,
                    }),
                    intent: Some(intent),
                },
            );
            executor.record_decision(profile, read_plan);
            let draft = self.activity_draft(node, executor).await;
            let activity = draft.map(|message| crate::chat::ExecutionMessage {
                message,
                acquisition: None,
            });
            executor.checkpoint(Some(control), activity).await?;
            self.charge(usage, 1).await?;
            self.role_event(node, &model, RoleStatus::Completed, "处理子代理工作区合并".into(), usage)
                .await?;
            self.emit(node.id, event.kind, event.intent).await?;
            return Ok((None, false, false));
        }

        // --- Standard Executor tool step (Read/Inspect/Edit/Replace/Run/ListModels/Conversation/SendUpdate/Done/Deliver/Blocked) ---
        control.review.begin_operation(&step);
        if matches!(&step, ExecutorStep::ListModels { .. }) {
            match self.wait_model(Some(stop), self.delegation_models()).await {
                Ok(models) => executor.set_delegation_models(models),
                Err(error) => {
                    if usage.input_tokens > 0 || usage.output_tokens > 0 {
                        executor.checkpoint(None::<&()>, None).await?;
                    }
                    self.charge_interrupted(node, &model, usage, 0, &error)
                        .await?;
                    return Err(error);
                }
            }
        }

        if let Some(effect) = pending_effect(&step) {
            control.pending_effects.push(PendingEffect {
                description: effect,
            });
            executor.checkpoint(Some(control), None).await?;
        }
        if let Some(summary) = running_step_summary(&step) {
            self.role_event(node, &model, RoleStatus::Running, summary, TokenUsage::default())
                .await?;
        }

        let needs_write_lock = matches!(
            &step,
            ExecutorStep::Edit { .. } | ExecutorStep::Replace { .. } | ExecutorStep::Run { .. }
        );
        let result = {
            let _read_guard = if !needs_write_lock {
                Some(workspace_lock.read().await)
            } else {
                None
            };
            let _write_guard = if needs_write_lock {
                Some(workspace_lock.write().await)
            } else {
                None
            };
            let action = executor.execute_step(step, Some(conversations));
            if !self.is_updating() {
                self.wait(Some(stop), async { Ok(action.await) }).await
            } else {
                Ok(action.await)
            }
        };

        let operation_usage = executor.take_usage();
        usage.add(operation_usage);
        let event = match result {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                self.charge(usage, 0).await?;
                self.role_event(node, &model, RoleStatus::Failed, error.to_string(), usage)
                    .await?;
                return Err(RoleError::new(error.to_string()).into());
            }
            Err(error) => {
                if control.pending_effects.len() == depth && operation_usage.total() > 0 {
                    executor.checkpoint(None::<&()>, None).await?;
                }
                self.charge_interrupted(node, &model, usage, 0, &error)
                    .await?;
                return Err(error);
            }
        };

        executor.record_decision(profile, read_plan);
        self.record_operation_result(executor, control, user_seq)
            .await?;
        if self.memory_enabled().await {
            if let Some((text, truncated)) = executor.latest_evidence() {
                let evidence = self
                    .runner
                    .store
                    .memory_evidence_bounded(self.task, "tool_observation", &text, truncated)
                    .await?;
                executor.set_latest_evidence_id(evidence.id);
            }
        }
        let failed = matches!(
            &event.kind,
            EventKind::ToolCall(call)
                if call.error.is_some() || call.exit_code.is_some_and(|code| code != 0)
        );
        let completion = match &event.kind {
            EventKind::ExecutorExited { reason, .. } => Some(reason.clone()),
            _ => None,
        };
        if let Some(summary) = executor.terminal_summary() {
            control.review.proposal = Some((summary, user_seq));
        }
        control.pending_effects.truncate(depth);

        let draft = if node.id != self.root || completion.is_none() {
            self.activity_draft(node, executor).await
        } else {
            None
        };
        let activity = if let Some(message) = draft {
            let mut acquisition = None;
            if message.kind == ChatKind::Tool {
                executor.set_latest_activity_id(message.id);
                if self.runner.memory.is_some() {
                    acquisition = executor.tool_acquisition();
                }
            }
            Some(crate::chat::ExecutionMessage {
                message,
                acquisition,
            })
        } else {
            None
        };
        let indexed = activity.as_ref().is_some_and(|a| a.acquisition.is_some());
        executor.checkpoint(Some(control), activity).await?;
        if indexed {
            if let Some(memory) = &self.runner.memory {
                memory.acquisition_ready.notify_one();
            }
        }
        self.charge(usage, 1).await?;
        self.role_event(
            node,
            &model,
            RoleStatus::Completed,
            "执行步骤完成".into(),
            usage,
        )
        .await?;
        self.emit(node.id, event.kind, event.intent).await?;
        Ok((completion, false, failed))
    }

    async fn spawn_delegation_async(
        self: &Arc<Self>,
        supervisor: &Arc<TaskSupervisor>,
        parent: &AgentNode,
        parent_effort: ReasoningEffort,
        parent_workspace: &std::path::Path,
        workspace_lock: &WorkspaceLock,
        delegation: Delegation,
    ) -> Result<(String, bool)> {
        if self.is_updating() {
            return Err(OrchestratorError::PausedForUpdate);
        }
        let auto_merge = delegation.auto_merge;
        let shared_context = delegation.shared_context.clone();
        let mut spawned = Vec::new();
        let mut errors = Vec::new();

        struct PreparedChild {
            node: AgentNode,
            activity_ids: Vec<Uuid>,
            fresh: bool,
            key_model: Option<String>,
            key_effort: Option<ReasoningEffort>,
        }
        let mut prepared = Vec::with_capacity(delegation.tasks.len());

        for task in delegation.tasks {
            if self.all_roles
                && task
                    .reasoning_effort
                    .as_ref()
                    .is_some_and(|effort| effort != &parent_effort)
            {
                errors.push(format!(
                    "{}: reasoning_effort is fixed to {} for all roles in this task.",
                    task.title,
                    parent_effort.as_str()
                ));
                continue;
            }
            let previous = if let Some(id) = task.resume_agent {
                let active_conflict = supervisor.registry().get(id).is_some_and(|a| {
                    matches!(
                        a.status,
                        AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
                    )
                });
                match self.runner.store.agent(self.task, id).await {
                    Ok(existing)
                        if existing.parent_id == Some(parent.id)
                            && existing.role == AgentRole::from(task.role)
                            && matches!(
                                existing.status,
                                AgentStatus::Succeeded
                                    | AgentStatus::Failed
                                    | AgentStatus::Cancelled
                            )
                            && !active_conflict =>
                    {
                        Some(existing)
                    }
                    _ => {
                        errors.push(format!(
                            "{}: cannot resume {id}; must be a finished direct child with the same role.",
                            task.title
                        ));
                        continue;
                    }
                }
            } else {
                None
            };

            let mut model_binding = match task.model {
                Some(model) => match self.delegated_binding(task.role.into(), &model).await? {
                    Some(binding) => Some(binding),
                    None => {
                        errors.push(format!(
                            "{}: requested model `{model}` is not listed by connected providers.",
                            task.title
                        ));
                        continue;
                    }
                },
                None => previous.as_ref().and_then(|n| n.model_binding.clone()),
            };

            if task.reasoning_effort.is_some()
                || parent.role != AgentRole::Assistant
                || model_binding.is_some()
            {
                let role = task.role.into();
                let mut binding = match model_binding {
                    Some(binding) => binding,
                    None => {
                        self.binding(role).await?;
                        self.runner
                            .store
                            .task_model_plan(self.task)
                            .await?
                            .map(|plan| plan.role(role).clone())
                            .unwrap_or_default()
                    }
                };
                binding.reasoning_effort = task.reasoning_effort.clone().or_else(|| {
                    previous
                        .as_ref()
                        .and_then(|n| n.model_binding.as_ref()?.reasoning_effort.clone())
                        .or_else(|| binding.reasoning_effort.clone())
                });
                let effective = if let Some(selection) = self.runner.config.roles.dynamic_models() {
                    selection
                        .models
                        .assigned_model(&binding, &parent_effort)
                        .await
                        .map_err(|e| RoleError::new(e.to_string()))?
                        .effort
                } else {
                    binding
                        .reasoning_effort
                        .unwrap_or_else(|| parent_effort.clone())
                };
                binding.reasoning_effort = Some(effective);
                model_binding = Some(binding);
            }

            let id = previous.as_ref().map_or_else(AgentId::new, |n| n.id);
            let child_node = AgentNode {
                id,
                task_id: self.task,
                parent_id: Some(parent.id),
                role: task.role.into(),
                model_binding: model_binding.clone(),
                title: task.title.clone(),
                instruction: task.instruction.clone(),
                verification: Some(task.dod),
                status: AgentStatus::Pending,
                result: String::new(),
            };
            prepared.push(PreparedChild {
                node: child_node,
                activity_ids: task.activity_ids,
                fresh: previous.is_none(),
                key_model: model_binding.as_ref().map(|b| b.model_override.clone()),
                key_effort: model_binding
                    .as_ref()
                    .and_then(|b| b.reasoning_effort.clone()),
            });
        }

        // Plan shared discovery groups (2+ identical fresh peers share one scout).
        let candidates: Vec<_> = prepared
            .iter()
            .map(|p| super::discovery::DiscoveryCandidate {
                title: p.node.title.as_str(),
                fresh: p.fresh,
                key: super::discovery::DiscoveryGroupKey {
                    role: p.node.role,
                    binding: Some(RoleSettings {
                        profile_id: String::new(),
                        model_override: p.key_model.clone().unwrap_or_default(),
                        reasoning_effort: p.key_effort.clone(),
                    }),
                },
            })
            .collect();
        let discovery_plan = Discovery::plan_groups(shared_context.as_deref(), &candidates);

        let worktree_root = self.runner.store.child_worktrees_dir();
        for (idx, item) in prepared.into_iter().enumerate() {
            let child_id = item.node.id;
            let wt = ChildWorktree::create(
                parent_workspace.to_path_buf(),
                worktree_root.clone(),
                self.task,
                child_id,
                workspace_lock,
            )
            .await
            .map_err(OrchestratorError::Workspace)?;
            let child_workspace = wt.path().to_path_buf();
            let meta = wt.meta().clone();

            self.save_node(&item.node).await?;
            if !item.activity_ids.is_empty() {
                let _ = self
                    .runner
                    .store
                    .put_context_state(
                        self.task,
                        child_id,
                        "inherited-activity",
                        &item.activity_ids,
                    )
                    .await;
            }
            let _ = self
                .runner
                .store
                .role_message(
                    self.task,
                    parent.id,
                    vec![child_id],
                    ChatKind::Message,
                    item.node.instruction.clone(),
                    None,
                )
                .await;

            let discovery = discovery_plan.groups.get(idx).cloned().flatten();

            spawned.push(json!({
                "agent_id": child_id,
                "title": item.node.title,
                "role": item.node.role,
                "status": "running",
                "auto_merge": auto_merge,
                "workspace": child_workspace.display().to_string(),
            }));

            self.spawn_child_actor(
                supervisor,
                parent.id,
                ActorSpawn {
                    node: item.node,
                    workspace: child_workspace,
                    discovery,
                    worktree: Some(meta),
                    auto_merge,
                },
            );
        }

        let is_error = spawned.is_empty() && !errors.is_empty();
        let obs = json!({
            "spawned": spawned,
            "errors": errors,
            "note": "Children are running asynchronously in isolated worktrees. Continue working in parallel, or call idle when you have no independent work left."
        })
        .to_string();
        Ok((obs, is_error))
    }

    async fn handle_agent_send(
        &self,
        supervisor: &Arc<TaskSupervisor>,
        sender: &AgentNode,
        recipient: &str,
        content: &str,
    ) -> Result<(String, bool)> {
        let trimmed = recipient.trim();
        if trimmed.eq_ignore_ascii_case("parent") {
            let Some(parent_id) = sender.parent_id else {
                return Ok((
                    json!({"error": "Root assistant has no parent agent."}).to_string(),
                    true,
                ));
            };
            self.runner
                .store
                .role_message(
                    self.task,
                    sender.id,
                    vec![parent_id],
                    ChatKind::Message,
                    content.to_owned(),
                    None,
                )
                .await?;
            self.runner
                .store
                .enqueue_actor_event(
                    self.task,
                    parent_id,
                    &ActorEvent::ChildMessage {
                        child_id: sender.id,
                        title: sender.title.clone(),
                        content: content.to_owned(),
                    },
                )
                .await?;
            return Ok((
                json!({
                    "status": "delivered",
                    "recipient": parent_id,
                    "direction": "child_to_parent"
                })
                .to_string(),
                false,
            ));
        }

        let Ok(uuid) = Uuid::parse_str(trimmed) else {
            return Ok((
                json!({"error": format!("Invalid recipient `{trimmed}`: expected direct child UUID or \"parent\".")})
                    .to_string(),
                true,
            ));
        };
        let target_id = AgentId(uuid);
        if !supervisor.registry().is_direct_child(sender.id, target_id) {
            return Ok((
                json!({"error": format!("Agent {target_id} is not a direct child of this role.")})
                    .to_string(),
                true,
            ));
        }
        let Some(target) = supervisor.registry().get(target_id) else {
            return Ok((
                json!({"error": format!("Agent {target_id} not found.")}).to_string(),
                true,
            ));
        };
        if !matches!(
            target.status,
            AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
        ) {
            return Ok((
                json!({"error": format!("Agent {target_id} is already finished ({:?}). Use delegate with resume_agent to continue it.", target.status)})
                    .to_string(),
                true,
            ));
        }

        self.runner
            .store
            .role_message(
                self.task,
                sender.id,
                vec![target_id],
                ChatKind::Message,
                content.to_owned(),
                None,
            )
            .await?;
        self.runner
            .store
            .enqueue_actor_event(
                self.task,
                target_id,
                &ActorEvent::ParentDirective {
                    from: sender.id,
                    content: content.to_owned(),
                },
            )
            .await?;
        Ok((
            json!({
                "status": "delivered",
                "recipient": target_id,
                "direction": "parent_to_child"
            })
            .to_string(),
            false,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_agent_merge(
        &self,
        supervisor: &Arc<TaskSupervisor>,
        parent_id: AgentId,
        child_id: AgentId,
        action: AgentMergeAction,
        workspace_lock: &WorkspaceLock,
        executor: &mut Executor,
        control: &mut ExecutionControl,
    ) -> Result<(String, bool)> {
        if !supervisor.registry().is_direct_child(parent_id, child_id) {
            return Ok((
                json!({"error": format!("Agent {child_id} is not a direct child of this role.")})
                    .to_string(),
                true,
            ));
        }
        let Some(info) = supervisor.registry().get(child_id) else {
            return Ok((
                json!({"error": format!("Agent {child_id} not found.")}).to_string(),
                true,
            ));
        };
        if matches!(
            info.status,
            AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
        ) {
            return Ok((
                json!({"error": format!("Agent {child_id} is still active ({:?}); wait for completion or cancel first.", info.status)})
                    .to_string(),
                true,
            ));
        }
        let Some(meta) = info.worktree else {
            return Ok((
                json!({"error": format!("Agent {child_id} has no retained worktree to merge or discard.")})
                    .to_string(),
                true,
            ));
        };
        let Some(wt) = ChildWorktree::from_meta(meta) else {
            return Ok((
                json!({"error": format!("Child worktree for {child_id} no longer exists on disk.")})
                    .to_string(),
                true,
            ));
        };

        let report = match action {
            AgentMergeAction::Merge => wt
                .merge_into_parent(workspace_lock)
                .await
                .map_err(OrchestratorError::Workspace)?,
            AgentMergeAction::Discard => wt
                .discard(workspace_lock)
                .await
                .map_err(OrchestratorError::Workspace)?,
        };
        self.record_merge_report(supervisor, parent_id, child_id, &report, executor, control)
            .await?;
        let obs = serde_json::to_string(&report).unwrap_or_else(|_| "{}".into());
        let is_error = matches!(report, MergeReport::Conflicted { .. });
        Ok((obs, is_error))
    }
}
