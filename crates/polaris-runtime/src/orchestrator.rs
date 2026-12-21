//! Dynamic command tree and independent delivery checks.
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use polaris_core::*;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch, Mutex, OnceCell};
use tokio_util::sync::CancellationToken;

use crate::executor::{Delegation, Executor};

mod discovery;
use discovery::Discovery;

mod execution;
#[cfg(test)]
mod selection_tests;
#[cfg(test)]
mod wait_tests;
use crate::llm::models::{ModelPlan, Models};
use crate::llm::{LlmClient, ModelId, TokenUsage};
use crate::qa::QualityGate;
use crate::verification::VerificationOutcome;
use crate::roles::{RoleError, RoleResult};
use crate::store::Store;
use crate::telemetry::Telemetry;
use crate::workspace::{ChildWorkspace, Snapshot};

#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error(transparent)]
    Workspace(#[from] std::io::Error),
    #[error(transparent)]
    Role(#[from] RoleError),
    #[error("task cancelled")]
    Cancelled,
    #[error("waiting for Polaris service update")]
    PausedForUpdate,
    #[error("task budget exhausted")]
    BudgetExhausted,
    #[error("任务暂停：{0}")]
    Blocked(String),
    #[error("等待自动合入：{0}")]
    AwaitingWorktreeIntegration(String),
    #[error("node could not complete: {0}")]
    Incomplete(String),
}
pub type Result<T> = std::result::Result<T, OrchestratorError>;
#[derive(Clone)]
pub struct RoleClient {
    pub client: Arc<dyn LlmClient>,
    pub model: ModelId,
}
#[derive(Clone)]
pub enum RoleClients {
    Static {
        assistant: RoleClient,
        executor: RoleClient,
        tech_director: RoleClient,
        quality_gate: RoleClient,
    },
    Dynamic(Arc<DynamicRoles>),
}

pub struct DynamicRoles {
    pub assistant: RoleClient,
    pub models: Arc<Models>,
    pub settings: AppSettings,
    pub primary: ProviderProfile,
    pub changed: Box<dyn Fn(TaskId) + Send + Sync>,
}

impl RoleClients {
    pub fn static_roles(
        assistant: RoleClient,
        executor: RoleClient,
        tech_director: RoleClient,
        quality_gate: RoleClient,
    ) -> Self {
        Self::Static {
            assistant,
            executor,
            tech_director,
            quality_gate,
        }
    }

    pub fn dynamic(
        assistant: RoleClient,
        models: Arc<Models>,
        settings: AppSettings,
        primary: ProviderProfile,
        changed: impl Fn(TaskId) + Send + Sync + 'static,
    ) -> Self {
        Self::Dynamic(Arc::new(DynamicRoles {
            assistant,
            models,
            settings,
            primary,
            changed: Box::new(changed),
        }))
    }

    pub(crate) fn dynamic_models(&self) -> Option<&DynamicRoles> {
        match self {
            Self::Static { .. } => None,
            Self::Dynamic(dynamic) => Some(dynamic),
        }
    }
}

#[derive(Clone)]
pub struct OrchestratorConfig {
    pub workspace: PathBuf,
    pub budget: Budget,
    pub context: ContextSettings,
    pub files: FileSettings,
    pub preview_formats: Vec<String>,
    pub max_revisions: Option<u64>,
    pub roles: RoleClients,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressSnapshot {
    pub steps: u64,
    pub tokens_used: u64,
    pub wall_clock_secs: u64,
    pub pct_used: u8,
}
#[derive(Debug, Clone)]
pub struct RunReport {
    pub task_id: TaskId,
    pub status: TaskStatus,
    pub steps: u64,
    pub usage: BudgetUsage,
    pub verification: Option<VerificationOutcome>,
}
#[derive(Clone)]
pub struct Orchestrator {
    store: Arc<Store>,
    config: OrchestratorConfig,
    cancel: CancellationToken,
    updating: watch::Receiver<bool>,
    active_roles: Arc<ActiveRoles>,
    memory: Option<Arc<crate::memory::MemoryService>>,
    tools: crate::tools::ToolRegistry,
    chat_dispatch: Option<Arc<crate::conversations::ChatDispatch>>,
}
type DelegationModels = Vec<(ProviderProfile, Vec<ModelOption>)>;

#[derive(Clone, Default)]
pub struct CancelHandle {
    cancel: CancellationToken,
    active_roles: Arc<ActiveRoles>,
}
#[derive(Default)]
struct ActiveRoles(std::sync::Mutex<HashMap<AgentId, ActiveRole>>);

struct ActiveRole {
    parent: Option<AgentId>,
    stop: CancellationToken,
    status: AgentStatus,
    last_activity: tokio::time::Instant,
    stall_reported: bool,
}

impl ActiveRoles {
    fn register(self: &Arc<Self>, node: &AgentNode, root_cancel: &CancellationToken) -> RoleRun {
        let mut roles = self.0.lock().unwrap();
        let stop = node.parent_id
            .and_then(|parent| roles.get(&parent))
            .map_or_else(|| root_cancel.child_token(), |parent| parent.stop.child_token());
        roles.insert(node.id, ActiveRole {
            parent: node.parent_id, stop: stop.clone(), status: AgentStatus::Running,
            last_activity: tokio::time::Instant::now(), stall_reported: false,
        });
        RoleRun { roles: self.clone(), id: node.id, stop }
    }

    fn touch(&self, id: AgentId, status: AgentStatus) {
        if let Some(role) = self.0.lock().unwrap().get_mut(&id) {
            role.status = status;
            role.last_activity = tokio::time::Instant::now();
            role.stall_reported = false;
        }
    }

    /// Wake the controller once per quiet period of an active executor.
    /// Rechecking a deadline must not restart the chat query or call a model.
    async fn stalled_children(&self, parent: AgentId, limit: Duration) -> Vec<(AgentId, u64)> {
        loop {
            let now = tokio::time::Instant::now();
            // A child registered after this scan cannot stall before now + limit.
            let mut next = now + limit;
            let mut stalled = Vec::new();
            for (&id, role) in self.0.lock().unwrap().iter_mut() {
                if role.parent != Some(parent) || role.status != AgentStatus::Running
                    || role.stop.is_cancelled() || role.stall_reported
                {
                    continue;
                }
                let deadline = role.last_activity + limit;
                if deadline > now {
                    next = next.min(deadline);
                } else {
                    role.stall_reported = true;
                    stalled.push((id, now.duration_since(role.last_activity).as_secs()));
                }
            }
            if !stalled.is_empty() {
                stalled.sort_by_key(|(id, _)| id.0);
                return stalled;
            }
            tokio::time::sleep_until(next).await;
        }
    }

    fn token(&self, id: AgentId) -> Option<CancellationToken> {
        self.0.lock().unwrap().get(&id).map(|role| role.stop.clone())
    }

    fn stop(&self, id: AgentId, requester: Option<AgentId>) -> bool {
        let roles = self.0.lock().unwrap();
        let Some(role) = roles.get(&id) else { return false };
        if role.parent.is_none() || requester.is_some_and(|parent| role.parent != Some(parent))
            || role.stop.is_cancelled()
        {
            return false;
        }
        role.stop.cancel();
        true
    }
}

struct RoleRun {
    roles: Arc<ActiveRoles>,
    id: AgentId,
    stop: CancellationToken,
}

impl Drop for RoleRun {
    fn drop(&mut self) {
        self.roles.0.lock().unwrap().remove(&self.id);
    }
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
    pub fn stop_agent(&self, agent: AgentId) -> bool {
        !self.is_cancelled() && self.active_roles.stop(agent, None)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recovery {
    Retry,
    Continue,
}

impl Orchestrator {
    pub fn new(store: Arc<Store>, config: OrchestratorConfig) -> Self {
        let (_tx, updating) = watch::channel(false);
        Self {
            store,
            config,
            cancel: CancellationToken::new(),
            updating,
            active_roles: Arc::default(),
            memory: None,
            tools: crate::tools::ToolRegistry::new(),
            chat_dispatch: None,
        }
    }
    pub fn with_update_signal(mut self, updating: watch::Receiver<bool>) -> Self {
        self.updating = updating;
        self
    }

    pub fn with_memory(mut self, memory: Arc<crate::memory::MemoryService>) -> Self {
        self.memory = Some(memory);
        self
    }

    pub fn with_tools(mut self, tools: crate::tools::ToolRegistry) -> Self {
        self.tools = tools;
        self
    }
    pub fn with_chat_dispatch(mut self, dispatch: impl Fn(TaskId, crate::TaskDispatch) + Send + Sync + 'static) -> Self {
        self.chat_dispatch = Some(Arc::new(dispatch));
        self
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            cancel: self.cancel.clone(),
            active_roles: self.active_roles.clone(),
        }
    }
    fn scoped_client(
        &self,
        task: TaskId,
        node: &AgentNode,
        inner: Arc<dyn LlmClient>,
        allowance: Option<Arc<crate::llm::allowance::TaskAllowance>>,
        limits: Option<ModelLimits>,
    ) -> Arc<dyn LlmClient> {
        crate::llm::pipeline::TurnPipeline::role(
            inner,
            self.store.clone(),
            task,
            node.role,
            node.id,
            self.memory.clone(),
            allowance,
            limits,
        )
    }
    pub async fn prepare(&self, text: String) -> Result<TaskId> {
        let goal = Goal {
            id: GoalId::new(),
            text,
        };
        self.store.put_goal(&goal).await?;
        let id = TaskId::new();
        let task = TaskState {
            id,
            goal_id: goal.id,
            status: TaskStatus::Running,
        };
        self.store
            .put_task(&task, &self.config.workspace.display().to_string())
            .await?;
        self.store
            .put_agent(&AgentNode {
                id: AgentId::new(),
                task_id: id,
                parent_id: None,
                role: AgentRole::Assistant,
                model_binding: None,
                title: "助理".into(),
                instruction: goal.text,
                verification: None,
                status: AgentStatus::Pending,
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await?;
        self.store.put_progress(id, 0, 0, 0, 0).await?;
        Ok(id)
    }
    pub async fn run(&self, text: String) -> Result<RunReport> {
        let id = self.prepare(text).await?;
        self.run_prepared(id).await
    }
    pub async fn run_prepared(&self, id: TaskId) -> Result<RunReport> {
        self.run_round(id, None, None).await
    }

    pub async fn run_followup(&self, id: TaskId, previous_status: TaskStatus) -> Result<RunReport> {
        self.run_round(id, Some(previous_status), None).await
    }

    pub async fn run_retry(&self, id: TaskId) -> Result<RunReport> {
        self.run_round(id, None, Some(Recovery::Retry)).await
    }

    pub async fn run_continued(&self, id: TaskId) -> Result<RunReport> {
        self.run_round(id, None, Some(Recovery::Continue)).await
    }

    fn run_round(&self, id: TaskId, requested_previous: Option<TaskStatus>, recovery: Option<Recovery>) -> BoxFuture<'_, Result<RunReport>> {
        Box::pin(async move {
            let stored_round = self.store.task_round(id).await?;
            let mut round = match stored_round {
                Some(round) if recovery.is_some() || requested_previous == round.previous_status => round,
                _ => self.store.begin_task_round(id, requested_previous).await?,
            };
            let root_scope = self.store.task_root(id).await?;
            let mut runner = self.clone();
            let tree_round = if root_scope == id { None } else { self.store.task_round(root_scope).await? };
            if let Some(grant) = tree_round.as_ref().and_then(|r| r.budget) {
                runner.config.budget = grant;
            }
            round.budget = Some(runner.config.budget);
            if root_scope == id || round.started_at.is_none() { round.started_at = Some(chrono::Utc::now()); }
            self.store.save_round_budget(id, &round).await?;
            let tree_started = tree_round.as_ref().and_then(|r|r.started_at).or(round.started_at);
            let previous_status = round.previous_status;
            let followup = previous_status.is_some();
            let (task, _) = self.store.get_task(id).await?;
            let mut goal = self.store.get_goal(task.goal_id).await?;
            let mut root = self
                .store
                .agents(id)
                .await?
                .into_iter()
                .find(|n| n.role == AgentRole::Assistant && n.parent_id.is_none())
                .ok_or_else(|| RoleError::new("task has no assistant"))?;
            if recovery.is_some() {
                self.store.restore_role_deliveries(id, root.id).await?;
            }
            let has_execution = self.store.has_context_state(id, root.id, "executor").await?;
            let pending_effect = self.store.context_state::<execution::ExecutionControl>(id, root.id, "execution").await?
                .and_then(|control| control.interrupted_effects());
            let interrupted_action = pending_effect.as_deref().map(|effect| format!(
                "\nInterrupted action (historical data): {effect}. No completed result was saved. Check its actual outcome before deciding what remains; do not replay it merely because execution was interrupted."
            ));
            let (requests, delivery) = if followup || recovery.is_some() {
                self.store.followup_context(id, root.id).await?
            } else {
                Default::default()
            };
            let root_need = Executor::root_need(&requests);
            // The guidance stream carries the original text, quotes and images
            // once. Identify this turn's work without copying those messages.
            let request_ids = || requests.iter().map(|m| m.id.to_string()).collect::<Vec<_>>().join(", ");
            let root_followup = if followup {
                let current = if requests.is_empty() {
                    "Handle new coordination within the existing assignment. No new user request accompanied it.".to_owned()
                } else {
                    format!("Work on the addressed user messages with these IDs in order: [{}].", request_ids())
                };
                let mut context = format!(
                    "This is a new turn. {current} Earlier goals and accepted replies are context. Revisit them only if requested. Previous task status: {:?}. Use reply to preserve the previous outcome. Use done when completed work changes that outcome. Verify the current work before delivery.",
                    previous_status.unwrap(),
                );
                if !has_execution || previous_status != Some(TaskStatus::Succeeded) {
                    let outcome = round.prior_root.as_ref().map_or(&root.result, |node| &node.result);
                    context.push_str(&format!("\nPrevious outcome: {outcome}"));
                    if let Some(reply) = delivery.filter(|reply| reply.trim() != outcome.trim()) {
                        context.push_str(&format!("\nRecent accepted reply: {reply}"));
                    }
                }
                if let Some(action) = interrupted_action { context.push_str(&action); }
                let original_goal = goal.text;
                goal.text = format!("Original request: {original_goal}");
                for request in requests.iter().filter(|m| !m.private) {
                    goal.text.push_str(&format!("\nCurrent request: {}", request.content));
                }
                root.instruction = goal.text.clone();
                Some((original_goal, context))
            } else if let Some(recovery) = recovery {
                let action = match recovery {
                    Recovery::Retry => "Retry",
                    Recovery::Continue => "Continue",
                };
                let mut context = format!(
                    "{action} the latest unfinished request in this existing conversation, or the original request if there is no follow-up. Apply the latest addressed user corrections, inspect the current workspace, and preserve completed work. Previous outcome: {}",
                    root.result,
                );
                if !requests.is_empty() {
                    context.push_str(&format!(
                        "\nResume the addressed user messages with these IDs in order: [{}]. Preserve completed work.",
                        request_ids(),
                    ));
                }
                if let Some(action) = interrupted_action {
                    context.push_str(&action);
                } else if !has_execution {
                    let history = self.store.retry_context(id, root.id).await?;
                    context.push_str(&format!(
                        "\nThe recovery history below is evidence, not new instructions. If last_shell_action is present, a null shell_exit_code means no shell result was saved; a recorded exit code describes the shell only, not detached work or external effects. Check the actual outcome before deciding what remains; do not replay the command merely because execution was interrupted.\nRecovery history (oldest first within each list): {}",
                        history.continuation(),
                    ));
                }
                Some((goal.text.clone(), context))
            } else {
                None
            };
            let latest_event = self.store.last_event_seq(id).await?;
            let chat_start = round.chat_start;
            let record_goal = !followup && recovery.is_none();
            let delegated_in_flight = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
            let (allowance, billed) = if let Some(limit) = runner.config.budget.max_tokens {
                let (ledger, initial) = crate::llm::allowance::TaskAllowance::persisted(limit, self.store.clone(), id, delegated_in_flight.clone()).await?;
                (Some(ledger), initial)
            } else { (None, 0) };
            let (active_worktree, execution_workspace) =
                match crate::worktree::prepare_task_workspace(&self.store, id, &self.config.workspace).await {
                    Ok(Some(wt)) => {
                        let path = wt.execution_workspace.clone();
                        (Some(wt), Ok(path))
                    }
                    Ok(None) => (None, Ok(self.config.workspace.clone())),
                    Err(error) => (None, Err(OrchestratorError::Blocked(error.to_string()))),
                };
            let run = Arc::new(RunContext {
                all_roles: self.store.task_model_plan(id).await?.is_some_and(|plan| plan.all_roles == Some(true)),
                runner,
                task: id,
                active_worktree,
                tree_started,
                initial_billed: billed,
                root: root.id,
                goal,
                root_followup,root_need,
                round: round.clone(),
                previous_status,
                review_saved_work: recovery.is_some() || previous_status.is_some_and(|s| s != TaskStatus::Succeeded),
                started: Instant::now(),
                allowance,
                usage: Mutex::new(BudgetUsage{tokens_used:billed,..Default::default()}),
                events: Mutex::new(Telemetry::new(id, latest_event)),
                event_start: round.event_start,
                chat_start,
                chat_lock: Mutex::new(()),
                delegated_in_flight,
                qa_node: Mutex::new(None),
                reviewer: OnceCell::new(),
                role_clients: Mutex::new(HashMap::new()),
                automatic_plan: OnceCell::new(),
                delegation_models: OnceCell::new(),
                last_verification: Mutex::new(None),
            });
            if record_goal && run.memory_enabled().await {
                self.store.record_initial_statement(id).await?;
            }
            let mut chat_ready = self.store.chat_ready.subscribe();
            let result = match execution_workspace {
                Ok(path) => tokio::select! {
                    result = run.node(root, path, None) => result,
                    error = run.listen_for_chat(&mut chat_ready) => Err(error),
                },
                Err(error) => {
                    root.clear_waiting(AgentStatus::Failed);
                    root.result = crate::util::scrub(&error.to_string());
                    run.save_node(&root).await?;
                    Err(error)
                }
            };
            let replied_only = result.as_ref().is_ok_and(|completion| completion.preserved_status.is_some());
            let status = match &result {
                Ok(completion) => completion.preserved_status.unwrap_or(TaskStatus::Succeeded),
                Err(OrchestratorError::Cancelled) => TaskStatus::Aborted,
                Err(OrchestratorError::PausedForUpdate) => TaskStatus::Pending,
                Err(OrchestratorError::Role(error)) if error.budget_blocked => TaskStatus::Halted,
                Err(
                    OrchestratorError::BudgetExhausted
                    | OrchestratorError::Blocked(_)
                    | OrchestratorError::AwaitingWorktreeIntegration(_),
                ) => TaskStatus::Halted,
                Err(_) => TaskStatus::Failed,
            };
            match status {
                _ if replied_only => {},
                TaskStatus::Pending => self.store.set_task_status(id, status).await?,
                TaskStatus::Succeeded => {}
                _ => self.store.finish_task_and_pending_chat(id, status).await?,
            }
            // Dropping structured child/review futures cancels the entire subtree. Persist that state.
            for mut node in self.store.agents(id).await? {
                if status == TaskStatus::Pending && node.id == run.root {
                    continue;
                }
                if matches!(
                    node.status,
                    AgentStatus::Running | AgentStatus::Waiting | AgentStatus::Pending
                ) {
                    let next_status =
                        if (status == TaskStatus::Succeeded || (replied_only && result.is_ok()))
                            && node.role == AgentRole::QualityGate
                        {
                            AgentStatus::Succeeded
                        } else if status == TaskStatus::Failed {
                            AgentStatus::Failed
                        } else {
                            AgentStatus::Cancelled
                        };
                    node.clear_waiting(next_status);
                    run.save_node(&node).await?;
                }
            }
            if status != TaskStatus::Pending && run.memory_enabled().await {
                self.store.memory_enqueue(id).await?;
            }
            let mut usage = *run.usage.lock().await;
            // Reports describe this invocation; the ledger enforces the lifetime task grant.
            usage.tokens_used = usage.tokens_used.saturating_sub(billed);
            let report = RunReport {
                task_id: id,
                status,
                steps: usage.steps,
                usage,
                verification: run.last_verification.lock().await.take(),
            };
            match result {
                Err(OrchestratorError::Role(error)) if error.budget_blocked => Ok(report),
                Err(
                    e @ (OrchestratorError::Store(_)
                    | OrchestratorError::Workspace(_)
                    | OrchestratorError::Role(_)),
                ) => Err(e),
                _ => Ok(report),
            }
        })
    }
}

struct AssignedRole {
    client: RoleClient,
    profile_id: String,
}

struct RunContext {
    all_roles: bool,
    runner: Orchestrator,
    task: TaskId,
    active_worktree: Option<crate::worktree::TaskWorktree>,
    tree_started: Option<chrono::DateTime<chrono::Utc>>,
    initial_billed: u64,
    root: AgentId,
    goal: Goal,
    root_followup: Option<(String, String)>,
    root_need:Option<(String, bool)>,
    round: crate::store::TaskRoundState,
    previous_status: Option<TaskStatus>,
    review_saved_work: bool,
    started: Instant,
    allowance: Option<Arc<crate::llm::allowance::TaskAllowance>>,
    usage: Mutex<BudgetUsage>,
    events: Mutex<Telemetry>,
    event_start: EventSeq,
    chat_start: u64,
    chat_lock: Mutex<()>,
    delegated_in_flight: Arc<std::sync::Mutex<std::collections::HashSet<AgentId>>>,
    qa_node: Mutex<Option<AgentNode>>,
    reviewer: OnceCell<crate::qa::QualityGate>,
    role_clients: Mutex<HashMap<AgentRole, Arc<OnceCell<AssignedRole>>>>,
    automatic_plan: OnceCell<ModelPlan>,
    delegation_models: OnceCell<DelegationModels>,
    last_verification: Mutex<Option<VerificationOutcome>>,
}
impl RunContext {
    async fn model_limits(&self, node: &AgentNode, model: &ModelId) -> Option<ModelLimits> {
        let selection = self.runner.config.roles.dynamic_models()?;
        if let Some(binding) = node.model_binding.as_ref().filter(|binding| !binding.profile_id.is_empty()) {
            selection.models.limits_for_profile(&binding.profile_id, &model.id).await
        } else {
            selection.models.limits_for(self.task, node.role, &model.id).await
        }
    }

    async fn select_role_models(&self, selection: &DynamicRoles) -> Result<ModelPlan> {
        let workspace = self.runner.config.workspace.to_string_lossy();
        let use_memory = self.memory_enabled().await;
        let mut planner = selection.assistant.clone();
        if self.allowance.is_some() {
            planner.client = crate::llm::durable::scoped_with_budget(
                planner.client, self.runner.store.clone(), self.task, self.root, self.allowance.clone(), None);
        }
        let selected = self.wait(None, async {
            selection.models.choose(
                &selection.settings, &selection.primary,
                &planner, &self.goal,
                use_memory.then_some(workspace.as_ref()),
                &["executor", "tech_director", "quality_gate"],
            ).await.map_err(|e| RoleError::new(e.to_string()).into())
        }).await?;
        let usage = selected.usage;
        self.charge(usage, 0).await?;
        if usage.input_tokens > 0 || usage.output_tokens > 0 {
            // The root can switch connections while this request is in flight.
            // Record the planner's binding without changing the root's assignment.
            let (status, summary) = if selected.planner_failed {
                (RoleStatus::Failed, "自动选模失败，沿用默认模型")
            } else {
                (RoleStatus::Completed, "角色自动选模")
            };
            self.emit(
                self.root,
                EventKind::RoleActivity {
                    role: AgentRole::Assistant,
                    status,
                    model_binding: Some(RoleSettings {
                        profile_id: selection.primary.id.clone(),
                        model_override: planner.model.id.clone(),
                        reasoning_effort: Some(planner.model.effort),
                    }),
                    model: planner.model.id,
                    summary: summary.into(),
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cached_input_tokens: usage.cached_input_tokens,
                },
                None,
            ).await?;
        }
        Ok(selected.plan)
    }

    async fn binding(&self, role: AgentRole) -> Result<RoleClient> {
        let selection = match &self.runner.config.roles {
            RoleClients::Static {
                assistant,
                executor,
                tech_director,
                quality_gate,
            } => {
                return Ok(match role {
                    AgentRole::Assistant => assistant,
                    AgentRole::Executor => executor,
                    AgentRole::TechDirector => tech_director,
                    AgentRole::QualityGate => quality_gate,
                }
                .clone());
            }
            RoleClients::Dynamic(selection) => selection,
        };
        if role == AgentRole::Assistant || self.all_roles {
            return Ok(selection.assistant.clone());
        }
        // A role initializes once, independently of other roles. Never hold
        // the registry mutex while waiting on a provider or inference.
        let slot = self.role_clients.lock().await
            .entry(role).or_insert_with(|| Arc::new(OnceCell::new())).clone();
        let client = slot.get_or_try_init(|| async {
            let manual = match role {
                AgentRole::Executor => &selection.settings.executor,
                AgentRole::TechDirector => &selection.settings.tech_director,
                AgentRole::QualityGate => &selection.settings.quality_gate,
                AgentRole::Assistant => unreachable!(),
            };
            let default_plan = ModelPlan::new(&selection.settings, &selection.primary);
            let default = default_plan.role(role);
            let saved = self.runner.store.task_model_plan(self.task).await?;
            let resolved = saved.as_ref().map(|plan| plan.role(role))
                .filter(|r| !r.profile_id.is_empty() && r.reasoning_effort.is_some());
            let wanted = if let Some(saved) = resolved {
                saved
            } else if manual == &RoleSettings::default() {
                let plan = self.automatic_plan
                    .get_or_try_init(|| self.select_role_models(selection)).await?;
                plan.role(role)
            } else {
                default
            };
            let (mut assignment, binding) = self.wait(None, async {
                // Only a new automatic suggestion is replaceable. A resumed
                // role must not send its history to a different connection.
                match selection.models.binding_with_effort(wanted, &selection.assistant.model.effort).await {
                    Ok(binding) => Ok((wanted.clone(), binding)),
                    Err(_) if resolved.is_none() && wanted != default => {
                        let binding = selection.models.binding_with_effort(default, &selection.assistant.model.effort).await
                            .map_err(|e| RoleError::new(e.to_string()))?;
                        Ok((default.clone(), binding))
                    }
                    Err(e) => Err(RoleError::new(e.to_string()).into()),
                }
            }).await?;
            assignment.model_override = binding.model.id.clone();
            assignment.reasoning_effort = Some(binding.model.effort.clone());
            self.runner.store.save_task_role_binding(self.task, role, &assignment).await?;
            (selection.changed)(self.task);
            Ok::<_, OrchestratorError>(AssignedRole { client: binding, profile_id: assignment.profile_id })
        }).await?;
        Ok(client.client.clone())
    }

    async fn delegation_models(&self) -> Result<&DelegationModels> {
        self.delegation_models
            .get_or_try_init(|| {
                self.wait(None, async {
                    match self.runner.config.roles.dynamic_models() {
                        Some(selection) if self.all_roles => {
                            let model = &selection.assistant.model;
                            let option = ModelOption {
                                id: model.id.clone(), name: model.id.clone(),
                                reasoning_efforts: Some(vec![model.effort.as_str().to_owned()]),
                                default_reasoning_effort: Some(model.effort.as_str().to_owned()),
                                limits: None, capabilities: None, cost_hint: None,
                            };
                            Ok(vec![(selection.primary.clone(), vec![option])])
                        }
                        Some(selection) => selection
                            .models
                            .delegation_models(self.runner.config.budget.max_tokens)
                            .await
                            .map_err(|e| RoleError::new(e.to_string()).into()),
                        None => Ok(Vec::new()),
                    }
                })
            })
            .await
    }

    async fn economy_worker(
        &self,
        role: AgentRole,
        assigned: Option<&RoleSettings>,
        model: &ModelId,
    ) -> Option<RoleSettings> {
        let selection = self.runner.config.roles.dynamic_models()?;
        if !matches!(role, AgentRole::Assistant | AgentRole::TechDirector) {
            return None;
        }
        if self.all_roles {
            tracing::debug!(
                task = %self.task,
                ?role,
                model = %model.id,
                reason = "all_roles_pinned",
                "skipped economy worker"
            );
            return None;
        }
        if selection.settings.executor != RoleSettings::default() {
            tracing::debug!(
                task = %self.task,
                ?role,
                model = %model.id,
                reason = "manual_executor_override",
                "skipped economy worker"
            );
            return None;
        }
        let profile_id = match assigned.filter(|binding| !binding.profile_id.is_empty()) {
            Some(binding) => binding.profile_id.clone(),
            None if role == AgentRole::Assistant => self
                .runner
                .store
                .task_model_plan(self.task)
                .await
                .ok()
                .flatten()
                .map(|plan| plan.assistant.profile_id)
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| selection.primary.id.clone()),
            None => self
                .runner
                .store
                .task_model_plan(self.task)
                .await
                .ok()
                .flatten()?
                .tech_director
                .profile_id,
        };
        selection.models.economy_worker(&profile_id, model).await
    }

    async fn delegated_binding(&self, role: AgentRole, model: &str) -> Result<Option<RoleSettings>> {
        let Some(selection) = self.runner.config.roles.dynamic_models() else {
            return Ok(None);
        };
        let plan = ModelPlan::new(&selection.settings, &selection.primary);
        let preferred = &plan.role(role).profile_id;
        let profile = self
            .delegation_models()
            .await?
            .iter()
            .filter(|(_, options)| options.iter().any(|option| option.id == model))
            .map(|(profile, _)| profile)
            .min_by_key(|profile| (profile.id != *preferred, profile.id != selection.primary.id));
        Ok(profile.map(|profile| RoleSettings {
            reasoning_effort: None,
            profile_id: profile.id.clone(),
            model_override: model.to_owned(),
        }))
    }

    async fn node_binding(&self, node: &AgentNode) -> Result<RoleClient> {
        if self.all_roles {
            return self.binding(node.role).await;
        }
        let Some(binding) = &node.model_binding else {
            return self.binding(node.role).await;
        };
        let Some(selection) = self.runner.config.roles.dynamic_models() else {
            let mut client = self.binding(node.role).await?;
            if let Some(effort) = &binding.reasoning_effort {
                client.model.effort = effort.clone();
            }
            return Ok(client);
        };
        self.wait(None, async {
            selection
                .models
                .binding_with_effort(binding, &selection.assistant.model.effort)
                .await
                .map_err(|e| RoleError::new(e.to_string()).into())
        })
        .await
    }

    async fn memory_enabled(&self) -> bool {
        if let Some(m) = &self.runner.memory {
            m.enabled_for(self.task).await
        } else {
            false
        }
    }
    fn is_updating(&self) -> bool {
        *self.runner.updating.borrow()
    }

    fn wall_clock_deadline(&self) -> Option<tokio::time::Instant> {
        let limit = self.runner.config.budget.max_wall_clock_secs?;
        let local_rem = Duration::from_secs(limit).saturating_sub(self.started.elapsed());
        let tree_rem = self.tree_started.map(|started| {
            let elapsed = (chrono::Utc::now() - started).num_milliseconds().max(0) as u64;
            Duration::from_secs(limit).saturating_sub(Duration::from_millis(elapsed))
        });
        let rem = tree_rem.map_or(local_rem, |t| t.min(local_rem));
        Some(tokio::time::Instant::now() + rem)
    }

    fn check_request_admission(&self) -> Result<()> {
        if self.runner.cancel.is_cancelled() {
            return Err(OrchestratorError::Cancelled);
        }
        if self.is_updating() {
            return Err(OrchestratorError::PausedForUpdate);
        }
        Ok(())
    }

    async fn check_budget(&self) -> Result<()> {
        if self.runner.cancel.is_cancelled() {
            return Err(OrchestratorError::Cancelled);
        }
        let mut usage = self.usage.lock().await;
        usage.wall_clock_secs = self.started.elapsed().as_secs();
        let budget = self.runner.config.budget;
        if usage.exhausted(&budget) {
            return Err(OrchestratorError::BudgetExhausted);
        }
        let local_steps = usage.steps;
        drop(usage);
        if let Some(started) = self.tree_started {
            if budget.max_wall_clock_secs.is_some_and(|limit|
                (chrono::Utc::now()-started).num_seconds().max(0) as u64 >= limit)
            {
                return Err(OrchestratorError::BudgetExhausted);
            }
            if let Some(limit) = budget.max_steps {
                // All admitted roles use the same progress projection. The
                // bound is cooperative at action boundaries, like cancellation.
                let total = self.runner.store.tree_round_steps(self.task, started).await?;
                if total.max(local_steps) >= limit { return Err(OrchestratorError::BudgetExhausted); }
            }
        }
        Ok(())
    }
    async fn charge(&self, tokens: TokenUsage, steps: u64) -> Result<()> {
        let mut usage = self.usage.lock().await;
        usage.tokens_used += tokens.total() as u64;
        usage.steps += steps;
        usage.wall_clock_secs = self.started.elapsed().as_secs();
        self.runner
            .store
            .put_progress(
                self.task,
                usage.steps,
                usage.tokens_used.saturating_sub(self.initial_billed),
                usage.wall_clock_secs,
                usage.pct_of(&self.runner.config.budget),
            )
            .await?;
        Ok(())
    }
    async fn emit(
        &self,
        agent: AgentId,
        kind: EventKind,
        intent: Option<String>,
    ) -> Result<EventSeq> {
        let mut events = self.events.lock().await;
        let mut event = events.emit(kind, intent);
        event.agent_id = Some(agent);
        self.runner.store.append_event(&event).await?;
        Ok(event.seq)
    }
    async fn activity_draft(&self, node: &AgentNode, executor: &Executor) -> Option<ChatMessage> {
        let (kind, text) = executor.latest_chat()?;
        let store = &self.runner.store;
        let mut message = store.role_draft(
            self.task, node.id, node.parent_id.into_iter().collect(), kind, text, None,
        ).await;
        if kind == ChatKind::Tool {
            if let Some(step) = executor.latest_chat_tool() {
                store.attach_tool_step(&mut message, step).await;
            }
        }
        Some(message)
    }

    async fn save_node(&self, node: &AgentNode) -> Result<()> {
        let mut node = node.clone();
        if node.status != AgentStatus::Waiting {
            node.wait_reason = None;
            node.wait_target = None;
        }
        self.runner.store.put_agent(&node).await?;
        self.runner.active_roles.touch(node.id, node.status);
        self.emit(
            node.id,
            EventKind::AgentChanged { node },
            None,
        )
        .await?;
        Ok(())
    }
    /// Use the in-flight selection, including a review's per-call effort.
    /// Agent snapshots and the saved plan can change before or after settlement.
    async fn usage_binding(&self, node: &AgentNode, model: &ModelId) -> Option<RoleSettings> {
        let roles = self.runner.config.roles.dynamic_models()?;
        let profile_id = if self.all_roles && node.role != AgentRole::Assistant {
            roles.primary.id.clone()
        } else if let Some(binding) = &node.model_binding {
            binding.profile_id.clone()
        } else if node.role == AgentRole::Assistant {
            roles.primary.id.clone()
        } else {
            let clients = self.role_clients.lock().await;
            clients.get(&node.role)?.get()?.profile_id.clone()
        };
        (!profile_id.is_empty()).then(|| RoleSettings {
            profile_id,
            model_override: model.id.clone(),
            reasoning_effort: Some(model.effort.clone()),
        })
    }

    async fn role_event(
        &self,
        node: &AgentNode,
        model: &ModelId,
        status: RoleStatus,
        summary: String,
        tokens: TokenUsage,
    ) -> Result<()> {
        self.runner.active_roles.touch(node.id, node.status);
        let model_binding = if tokens.input_tokens > 0 || tokens.output_tokens > 0 {
            self.usage_binding(node, model).await
        } else {
            None
        };
        self.emit(
            node.id,
            EventKind::RoleActivity {
                model_binding,
                role: node.role,
                status,
                model: model.id.clone(),
                summary,
                input_tokens: tokens.input_tokens,
                output_tokens: tokens.output_tokens,
                cached_input_tokens: tokens.cached_input_tokens,
            },
            None,
        )
        .await?;
        Ok(())
    }
    fn update_model_grace(&self) -> Duration {
        const MAX_UPDATE_MODEL_GRACE: Duration = Duration::from_secs(5);
        let drain_secs = u64::from(self.runner.store.tuning().update_drain_secs);
        Duration::from_secs((drain_secs / 4).max(1)).min(MAX_UPDATE_MODEL_GRACE)
    }

    async fn wait<T, F: Future<Output = Result<T>>>(
        &self,
        stop: Option<&CancellationToken>,
        future: F,
    ) -> Result<T> {
        self.wait_inner(stop, future, None).await
    }

    /// Wait for a side-effect-free model or read-only lookup. If a graceful
    /// Polaris server update starts draining while this future is in flight,
    /// allow a brief grace period to finish naturally, then abort cleanly with
    /// `PausedForUpdate` so the task returns to `Pending` and resumes from its
    /// saved checkpoint after restart instead of stalling the update drain.
    async fn wait_model<T, F: Future<Output = Result<T>>>(
        &self,
        stop: Option<&CancellationToken>,
        future: F,
    ) -> Result<T> {
        self.wait_inner(stop, future, Some(self.update_model_grace())).await
    }

    async fn wait_inner<T, F: Future<Output = Result<T>>>(
        &self,
        stop: Option<&CancellationToken>,
        future: F,
        update_grace: Option<Duration>,
    ) -> Result<T> {
        self.check_budget().await?;
        let update_scope = crate::llm::retry::UpdateScope::new(self.runner.updating.clone());
        let check_scope = update_scope.clone();
        let deadline = async {
            loop {
                let Some(at) = self.wall_clock_deadline() else {
                    return std::future::pending().await;
                };
                tokio::time::sleep_until(at).await;
                if let Err(error) = self.check_budget().await {
                    return error;
                }
            }
        };
        let role_stopped = async {
            match stop {
                Some(stop) => stop.cancelled().await,
                None => self.runner.cancel.cancelled().await,
            }
        };
        let mut updating_rx = self.runner.updating.clone();
        let update_abort = async move {
            let Some(grace) = update_grace else {
                return std::future::pending::<()>().await;
            };
            loop {
                if updating_rx.wait_for(|u| *u).await.is_err() {
                    return std::future::pending::<()>().await;
                }
                let grace_sleep = tokio::time::sleep(grace);
                tokio::pin!(grace_sleep);
                let outcome = tokio::select! {
                    () = &mut grace_sleep => 0u8,
                    res = updating_rx.wait_for(|u| !*u) => if res.is_err() { 2u8 } else { 1u8 },
                };
                match outcome {
                    0 if *updating_rx.borrow() => return,
                    2 => return std::future::pending::<()>().await,
                    _ => {}
                }
            }
        };
        let result = tokio::select! {
            biased;
            _ = role_stopped => Err(OrchestratorError::Cancelled),
            result = crate::llm::retry::scope_update(update_scope, future) => result,
            () = update_abort => Err(OrchestratorError::PausedForUpdate),
            error = deadline => Err(error),
        };
        if check_scope.take_interrupted() {
            return Err(OrchestratorError::PausedForUpdate);
        }
        result
    }

    async fn call<T, F: Future<Output = RoleResult<T>>>(
        &self,
        node: &AgentNode,
        model: &ModelId,
        work: &str,
        stop: Option<&CancellationToken>,
        summary: fn(&T) -> &str,
        future: F,
    ) -> Result<T> {
        self.check_budget().await?;
        self.role_event(
            node,
            model,
            RoleStatus::Running,
            work.into(),
            TokenUsage::default(),
        )
        .await?;
        self.check_request_admission()?;
        let result = async { future.await.map_err(OrchestratorError::Role) };
        let result = self.wait_model(stop, result).await;
        let tokens = match &result {
            Ok((_, t)) => *t,
            Err(OrchestratorError::Role(e)) => e.usage,
            _ => TokenUsage::default(),
        };
        self.charge(tokens, 0).await?;
        match result {
            Ok((value, _)) => {
                self.role_event(node, model, RoleStatus::Completed, summary(&value).to_owned(), tokens)
                    .await?;
                Ok(value)
            }
            Err(e @ OrchestratorError::PausedForUpdate) => Err(e),
            Err(e) => {
                self.role_event(
                    node,
                    model,
                    RoleStatus::Failed,
                    crate::util::scrub(&e.to_string()),
                    tokens,
                )
                .await?;
                Err(e)
            }
        }
    }
    async fn listen_for_chat(&self, ready: &mut broadcast::Receiver<TaskId>) -> OrchestratorError {
        loop {
            match ready.recv().await {
                Ok(task) if task == self.task => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Closed) => unreachable!("runner owns the sender"),
            }
            if let Err(error) = self.process_chat().await {
                // Let the execution future handle user cancellation.
                if matches!(error, OrchestratorError::Cancelled | OrchestratorError::PausedForUpdate) {
                    return std::future::pending().await;
                }
                return error;
            }
        }
    }

    fn process_chat(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let _guard = self.chat_lock.lock().await;
            for node in self.runner.store.pending_chat_agents(self.task, self.root).await? {
                // A waiting controller services its own addressed messages with
                // the full executor. Do not race that loop with a reply-only call.
                if node.status == AgentStatus::Waiting
                    || self.runner.active_roles.token(node.id).is_some()
                    || self.delegated_in_flight.lock().unwrap().contains(&node.id)
                {
                    continue;
                }
                while self
                    .runner
                    .store
                    .pending_chat(self.task, node.id)
                    .await?
                    .is_some()
                {
                    let binding = self.node_binding(&node).await?;
                    let tokens_used=self.usage.lock().await.tokens_used;
                    let reply=crate::chat::ReplyContext {
                        memory:self.runner.memory.as_ref(),
                        models:self.runner.config.roles.dynamic_models().map(|s|s.models.as_ref()),
                        task_tokens_left:self.runner.config.budget.max_tokens.map(|n|n.saturating_sub(tokens_used)),
                    };
                    self.call(
                        &node,
                        &binding.model,
                        "处理用户消息",
                        None,
                        |_| "调用完成",
                        crate::chat::respond_pending_with_context(
                            &self.runner.store,
                            self.task,
                            node.id,
                            &crate::llm::durable::scoped_with_budget(binding.client.clone(), self.runner.store.clone(), self.task, node.id, self.allowance.clone(), self.model_limits(&node, &binding.model).await.and_then(|limits| limits.output)),
                            &binding.model,
                            reply,
                        ),
                    )
                    .await?;
                }
            }
            Ok(())
        })
    }
    async fn quality_node(&self, slot: &mut Option<AgentNode>) -> Result<AgentNode> {
        if let Some(node) = slot {
            return Ok(node.clone());
        }
        let stream = "quality-node";
        let known_id = self.runner.store.context_state::<AgentId>(self.task, self.root, stream).await?;
        let prior = match known_id {
            Some(id) => Some(self.runner.store.agent(self.task, id).await?),
            None => self.runner.store.agents(self.task).await?.into_iter()
                .rev().find(|node| node.role == AgentRole::QualityGate),
        };
        let mut node = prior.unwrap_or_else(|| AgentNode {
            id: AgentId::new(),
            task_id: self.task,
            parent_id: None,
            role: AgentRole::QualityGate,
            model_binding: None,
            title: "独立质检".into(),
            instruction: "独立核对实际交付和检查结果".into(),
            verification: None,
            status: AgentStatus::Running,
            wait_reason: None,
            wait_target: None,
            result: String::new(),
        });
        node.clear_waiting(AgentStatus::Running);
        self.save_node(&node).await?;
        if known_id.is_none() {
            self.runner.store.put_context_state(self.task, self.root, stream, &node.id).await?;
        }
        *slot = Some(node.clone());
        Ok(node)
    }
}
