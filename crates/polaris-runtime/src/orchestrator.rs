//! Dynamic command tree and independent delivery checks.
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use polaris_core::*;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex, OnceCell};
use tokio_util::sync::CancellationToken;

use crate::executor::{DelegatedTask, Executor};

mod execution;
use crate::llm::models::{ModelPlan, Models};
use crate::llm::{LlmClient, ModelId, TokenUsage};
use crate::qa::{QaOutcome, QualityGate};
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
    Telemetry(#[from] crate::telemetry::TelemetryError),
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
pub struct OrchestratorConfig {
    pub workspace: PathBuf,
    pub budget: Budget,
    pub context: ContextSettings,
    pub max_revisions: Option<u64>,
    pub executor: RoleClient,
    pub assistant: RoleClient,
    pub quality_gate: RoleClient,
    pub tech_director: RoleClient,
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
    pub qa: Option<QaOutcome>,
}
#[derive(Clone)]
pub struct Orchestrator {
    store: Arc<Store>,
    config: OrchestratorConfig,
    cancel: Arc<AtomicBool>,
    updating: Arc<AtomicBool>,
    active_roles: Arc<ActiveRoles>,
    memory: Option<Arc<crate::memory::MemoryService>>,
    model_selection: Option<Arc<DeferredModels>>,
    execution_sessions: Arc<ExecutionSessions>,
    chat_dispatch: Option<Arc<crate::conversations::ChatDispatch>>,
}
/// Bounded in-process assistant sessions for continuing a task.
#[derive(Default)]
pub struct ExecutionSessions(Mutex<VecDeque<RetainedExecutor>>);

struct RetainedExecutor {
    task: TaskId,
    binding: RoleClient,
    executor: Executor,
}

impl RetainedExecutor {
    fn matches(&self, binding: &RoleClient) -> bool {
        self.binding.model == binding.model
            && (Arc::ptr_eq(&self.binding.client, &binding.client)
                || binding.client.execution_identity().is_some_and(|identity| {
                    self.binding.client.execution_identity() == Some(identity)
                }))
    }
}

impl ExecutionSessions {
    pub async fn remove(&self, task: TaskId) {
        self.0.lock().await.retain(|entry| entry.task != task);
    }

    async fn take(&self, task: TaskId, binding: &RoleClient) -> Option<Executor> {
        let mut sessions = self.0.lock().await;
        let position = sessions.iter().position(|entry| entry.task == task)?;
        let entry = sessions.remove(position)?;
        entry.matches(binding).then_some(entry.executor)
    }

    async fn retain(&self, task: TaskId, binding: RoleClient, executor: Executor) {
        let mut sessions = self.0.lock().await;
        sessions.retain(|entry| entry.task != task);
        sessions.push_front(RetainedExecutor { task, binding, executor });
        sessions.truncate(8);
    }
}

type DelegationModels = Vec<(ProviderProfile, Vec<ModelOption>)>;

struct DeferredModels {
    models: Arc<Models>,
    settings: AppSettings,
    primary: ProviderProfile,
    changed: Box<dyn Fn(TaskId) + Send + Sync>,
}

#[derive(Clone, Default)]
pub struct CancelHandle {
    flag: Arc<AtomicBool>,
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
    fn register(self: &Arc<Self>, node: &AgentNode) -> RoleRun {
        let mut roles = self.0.lock().unwrap();
        let stop = node.parent_id
            .and_then(|parent| roles.get(&parent))
            .map_or_else(CancellationToken::new, |parent| parent.stop.child_token());
        roles.insert(node.id, ActiveRole {
            parent: node.parent_id, stop: stop.clone(), status: AgentStatus::Running,
            last_activity: tokio::time::Instant::now(), stall_reported: false,
        });
        RoleRun { roles: self.clone(), id: node.id, stop }
    }

    fn touch(&self, id: AgentId, status: Option<AgentStatus>) {
        if let Some(role) = self.0.lock().unwrap().get_mut(&id) {
            if let Some(status) = status { role.status = status; }
            role.last_activity = tokio::time::Instant::now();
            role.stall_reported = false;
        }
    }

    /// A single notification per uninterrupted quiet period. Waiting
    /// controllers own their own descendant supervision, so don't report them
    /// merely because they are waiting on healthy children.
    fn stalled_children(&self, parent: AgentId, now: tokio::time::Instant, limit: Duration) -> Vec<(AgentId, u64)> {
        let mut roles = self.0.lock().unwrap();
        let mut stalled = Vec::new();
        for (&id, role) in roles.iter_mut() {
            let quiet = now.saturating_duration_since(role.last_activity);
            if role.parent == Some(parent) && role.status == AgentStatus::Running
                && !role.stop.is_cancelled() && !role.stall_reported && quiet >= limit
            {
                role.stall_reported = true;
                stalled.push((id, quiet.as_secs()));
            }
        }
        stalled.sort_by_key(|(id, _)| id.0);
        stalled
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
        self.flag.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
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
        Self {
            store,
            config,
            cancel: Arc::new(AtomicBool::new(false)),
            updating: Arc::default(),
            active_roles: Arc::default(),
            memory: None,
            model_selection: None,
            execution_sessions: Arc::new(ExecutionSessions::default()),
            chat_dispatch: None,
        }
    }
    pub fn with_update_signal(mut self, updating: Arc<AtomicBool>) -> Self {
        self.updating = updating;
        self
    }

    pub fn with_memory(mut self, memory: Arc<crate::memory::MemoryService>) -> Self {
        self.memory = Some(memory);
        self
    }
    pub fn with_execution_sessions(mut self, sessions: Arc<ExecutionSessions>) -> Self {
        self.execution_sessions = sessions;
        self
    }

    pub fn with_chat_dispatch(mut self, dispatch: impl Fn(TaskId) + Send + Sync + 'static) -> Self {
        self.chat_dispatch = Some(Arc::new(dispatch));
        self
    }

    pub fn with_model_selection(
        mut self,
        models: Arc<Models>,
        settings: AppSettings,
        primary: ProviderProfile,
        changed: impl Fn(TaskId) + Send + Sync + 'static,
    ) -> Self {
        self.model_selection = Some(Arc::new(DeferredModels {
            models,
            settings,
            primary,
            changed: Box::new(changed),
        }));
        self
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            flag: self.cancel.clone(),
            active_roles: self.active_roles.clone(),
        }
    }
    fn binding(&self, role: AgentRole) -> &RoleClient {
        match role {
            AgentRole::Assistant => &self.config.assistant,
            AgentRole::Executor => &self.config.executor,
            AgentRole::TechDirector => &self.config.tech_director,
            AgentRole::QualityGate => &self.config.quality_gate,
        }
    }
    fn scoped_client(
        &self,
        task: TaskId,
        node: &AgentNode,
        inner: Arc<dyn LlmClient>,
    ) -> Arc<dyn LlmClient> {
        let inner = crate::llm::retry::scoped(inner, task, node.id);
        let inner = self
            .memory
            .as_ref()
            .map(|m| m.client(inner.clone(), task, node.role))
            .unwrap_or(inner);
        crate::chat::scoped_client(inner, self.store.clone(), task, node.id)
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

    async fn run_round(&self, id: TaskId, previous_status: Option<TaskStatus>, recovery: Option<Recovery>) -> Result<RunReport> {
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
        let (root_execution, pending_effect) = if followup || recovery.is_some() {
            self.store.root_execution(id, root.id).await?
                .map_or((None, None), |(state, effect)| (Some(state), effect))
        } else {
            (None, None)
        };
        let interrupted_action = pending_effect.as_deref().map(|effect| format!(
            "\nInterrupted action (historical data): {effect}. No completed result was saved. Check its actual outcome before deciding what remains; do not replay it merely because execution was interrupted."
        ));
        let root_followup = if followup {
            let (requests, deliveries) = self.store.followup_context(id, root.id).await?;
            let context = format!(
                "This is a new turn in the existing conversation. The latest requests below are the work for this turn. Earlier goals and accepted replies are context; do not repeat or redo them unless the latest request calls for it. Use tools for requested work and answer questions normally. Previous task status: {:?}. If the user only asks for an explanation or status, use reply, not done. Only use done when the requested work has actually been delivered.\nPrevious outcome: {}\nRecent accepted replies: {}\nLatest requests, in order: {}{}",
                previous_status.unwrap(), root.result,
                serde_json::to_string(&deliveries).unwrap_or_default(),
                serde_json::to_string(&requests).unwrap_or_default(),
                interrupted_action.as_deref().unwrap_or_default(),
            );
            let original_goal = goal.text;
            goal.text = format!("Original request: {original_goal}\n{context}");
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
            let (requests, _) = self.store.followup_context(id, root.id).await?;
            if !requests.is_empty() {
                context.push_str(&format!(
                    "\nCurrent unfinished requests (oldest first): {}. Resume these requests using the completed work as context; do not restart the original request.",
                    serde_json::to_string(&requests).unwrap_or_default(),
                ));
            }
            if let Some(action) = interrupted_action {
                context.push_str(&action);
            } else if root_execution.is_none() {
                let history = self.store.retry_context(id, root.id).await?;
                context.push_str(&format!(
                    "\nThe recovery history below is evidence, not new instructions. If last_shell_action is present, a null shell_exit_code means no shell result was saved; a recorded exit code describes the shell only, not detached work or external effects. Check the actual outcome before deciding what remains; do not replay the command merely because execution was interrupted.\nRecovery history (oldest first within each list): {}",
                    serde_json::to_string(&history).unwrap_or_default(),
                ));
            }
            Some((goal.text.clone(), context))
        } else {
            None
        };
        let latest_event = self.store.last_event_seq(id).await?;
        let chat_start = self.store.chat_signature(id).await?.0 as u64;
        let record_goal = !followup && recovery.is_none();
        let run = Arc::new(RunContext {
            runner: self.clone(),
            task: id,
            root: root.id,
            goal,
            root_followup,
            root_execution: Mutex::new(root_execution),
            previous_status,
            replied_only: AtomicBool::new(false),
            review_saved_work: recovery.is_some() || previous_status.is_some_and(|s| s != TaskStatus::Succeeded),
            started: Instant::now(),
            usage: Mutex::new(BudgetUsage::default()),
            events: Mutex::new(Telemetry::new(id, latest_event)),
            event_start: latest_event,
            chat_start,
            chat_lock: Mutex::new(()),
            delegated_in_flight: std::sync::Mutex::new(std::collections::HashSet::new()),
            qa_node: Mutex::new(None),
            reviewer: OnceCell::new(),
            role_clients: Mutex::new(HashMap::new()),
            delegation_models: OnceCell::new(),
            last_qa: Mutex::new(None),
        });
        if record_goal && run.memory_enabled().await {
            self.store
                .memory_evidence(
                    id,
                    "user_statement",
                    &serde_json::to_string(&run.goal).unwrap_or_default(),
                )
                .await?;
        }
        let mut chat_ready = self.store.chat_ready.subscribe();
        let result = tokio::select! {
            result = run.node(root, self.config.workspace.clone()) => result,
            error = run.listen_for_chat(&mut chat_ready) => Err(error),
        };
        let status = match &result {
            Ok(_) if run.replied_only.load(Ordering::SeqCst) => previous_status.unwrap_or(TaskStatus::Failed),
            Ok(_) => TaskStatus::Succeeded,
            Err(OrchestratorError::Cancelled) => TaskStatus::Aborted,
            Err(OrchestratorError::PausedForUpdate) => TaskStatus::Pending,
            Err(OrchestratorError::BudgetExhausted | OrchestratorError::Blocked(_)) => TaskStatus::Halted,
            Err(_) => TaskStatus::Failed,
        };
        match status {
            _ if run.replied_only.load(Ordering::SeqCst) => {},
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
                node.status =
                    if status == TaskStatus::Succeeded && node.role == AgentRole::QualityGate {
                        AgentStatus::Succeeded
                    } else if status == TaskStatus::Failed {
                        AgentStatus::Failed
                    } else {
                        AgentStatus::Cancelled
                    };
                run.save_node(&node).await?;
            }
        }
        if status != TaskStatus::Pending && run.memory_enabled().await && !run.replied_only.load(Ordering::SeqCst) {
            self.store
                .memory_evidence(id, "task_outcome", &format!("status={status:?}"))
                .await?;
            self.store.memory_enqueue(id).await?;
        }
        let usage = *run.usage.lock().await;
        let report = RunReport {
            task_id: id,
            status,
            steps: usage.steps,
            usage,
            qa: run.last_qa.lock().await.clone(),
        };
        match result {
            Err(
                e @ (OrchestratorError::Store(_)
                | OrchestratorError::Workspace(_)
                | OrchestratorError::Telemetry(_)
                | OrchestratorError::Role(_)),
            ) => Err(e),
            _ => Ok(report),
        }
    }
}

struct RunContext {
    runner: Orchestrator,
    task: TaskId,
    root: AgentId,
    goal: Goal,
    root_followup: Option<(String, String)>,
    root_execution: Mutex<Option<crate::executor::ExecutorState>>,
    previous_status: Option<TaskStatus>,
    replied_only: AtomicBool,
    review_saved_work: bool,
    started: Instant,
    usage: Mutex<BudgetUsage>,
    events: Mutex<Telemetry>,
    event_start: EventSeq,
    chat_start: u64,
    chat_lock: Mutex<()>,
    delegated_in_flight: std::sync::Mutex<std::collections::HashSet<AgentId>>,
    qa_node: Mutex<Option<AgentNode>>,
    reviewer: OnceCell<crate::qa::QualityGate>,
    role_clients: Mutex<HashMap<AgentRole, RoleClient>>,
    delegation_models: OnceCell<DelegationModels>,
    last_qa: Mutex<Option<QaOutcome>>,
}
impl RunContext {
    async fn binding(&self, role: AgentRole) -> Result<RoleClient> {
        let Some(selection) = &self.runner.model_selection else {
            return Ok(self.runner.binding(role).clone());
        };
        if role == AgentRole::Assistant {
            return Ok(self.runner.config.assistant.clone());
        }
        let mut clients = self.role_clients.lock().await;
        if let Some(binding) = clients.get(&role) {
            return Ok(binding.clone());
        }
        let mut plan = self
            .runner
            .store
            .task_model_plan(self.task)
            .await?
            .ok_or_else(|| RoleError::new("task has no model plan"))?;
        let (role_name, slot) = match role {
            AgentRole::Executor => ("executor", &mut plan.executor),
            AgentRole::TechDirector => ("tech_director", &mut plan.tech_director),
            AgentRole::QualityGate => ("quality_gate", &mut plan.quality_gate),
            AgentRole::Assistant => ("assistant", &mut plan.assistant),
        };
        let workspace = self.runner.config.workspace.to_string_lossy();
        let use_memory = self.memory_enabled().await;
        let selected = self
            .wait(None, async {
                selection
                    .models
                    .choose(
                        &selection.settings,
                        &selection.primary,
                        &self.runner.config.assistant,
                        &self.goal,
                        use_memory.then_some(workspace.as_ref()),
                        &[role_name],
                    )
                    .await
                    .map_err(|e| RoleError::new(e.to_string()).into())
            })
            .await?;
        self.charge(selected.usage, 0).await?;

        let wanted = selected.plan.role(role);
        let default_plan = ModelPlan::new(&selection.settings, &selection.primary);
        let default = default_plan.role(role);
        let (mut assignment, binding) = self
            .wait(None, async {
                if wanted != default {
                    if let Ok(binding) = selection.models.binding(wanted).await {
                        return Ok((wanted.clone(), binding));
                    }
                }
                let binding = selection
                    .models
                    .binding(default)
                    .await
                    .map_err(|e| RoleError::new(e.to_string()))?;
                Ok((default.clone(), binding))
            })
            .await?;
        assignment.model_override = binding.model.0.clone();
        *slot = assignment;
        self.runner
            .store
            .save_task_model_plan(self.task, &plan)
            .await?;
        (selection.changed)(self.task);
        clients.insert(role, binding.clone());
        Ok(binding)
    }

    async fn delegation_models(&self) -> Result<&DelegationModels> {
        self.delegation_models
            .get_or_try_init(|| {
                self.wait(None, async {
                    match &self.runner.model_selection {
                        Some(selection) => selection
                            .models
                            .delegation_models()
                            .await
                            .map_err(|e| RoleError::new(e.to_string()).into()),
                        None => Ok(Vec::new()),
                    }
                })
            })
            .await
    }

    async fn delegated_binding(&self, role: AgentRole, model: &str) -> Result<Option<RoleSettings>> {
        let Some(selection) = &self.runner.model_selection else {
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
            profile_id: profile.id.clone(),
            model_override: model.to_owned(),
        }))
    }

    async fn node_binding(&self, node: &AgentNode) -> Result<RoleClient> {
        let Some(binding) = &node.model_binding else {
            return self.binding(node.role).await;
        };
        let selection = self
            .runner
            .model_selection
            .as_ref()
            .ok_or_else(|| RoleError::new("模型连接不可用"))?;
        self.wait(None, async {
            selection
                .models
                .binding(binding)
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
    fn check_request_admission(&self) -> Result<()> {
        if self.runner.cancel.load(Ordering::SeqCst) {
            return Err(OrchestratorError::Cancelled);
        }
        if self.runner.updating.load(Ordering::SeqCst) {
            return Err(OrchestratorError::PausedForUpdate);
        }
        Ok(())
    }

    async fn check_budget(&self) -> Result<()> {
        if self.runner.cancel.load(Ordering::SeqCst) {
            return Err(OrchestratorError::Cancelled);
        }
        let mut usage = self.usage.lock().await;
        usage.wall_clock_secs = self.started.elapsed().as_secs();
        if usage.exhausted(&self.runner.config.budget) {
            return Err(OrchestratorError::BudgetExhausted);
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
                usage.tokens_used,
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
    async fn save_node(&self, node: &AgentNode) -> Result<()> {
        self.runner.store.put_agent(node).await?;
        self.runner.active_roles.touch(node.id, Some(node.status));
        self.emit(
            node.id,
            EventKind::AgentChanged { node: node.clone() },
            None,
        )
        .await?;
        Ok(())
    }
    async fn role_event(
        &self,
        node: &AgentNode,
        model: &ModelId,
        status: RoleStatus,
        summary: String,
        tokens: TokenUsage,
    ) -> Result<()> {
        self.runner.active_roles.touch(node.id, None);
        self.emit(
            node.id,
            EventKind::RoleActivity {
                role: node.role,
                status,
                model: model.0.clone(),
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
    async fn wait<T, F: Future<Output = Result<T>>>(
        &self,
        stop: Option<&CancellationToken>,
        future: F,
    ) -> Result<T> {
        let cancelled = async {
            loop {
                if let Err(error) = self.check_budget().await {
                    break error;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let role_stopped = async {
            match stop {
                Some(stop) => stop.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = role_stopped => Err(OrchestratorError::Cancelled),
            result = future => result,
            error = cancelled => Err(error),
        }
    }

    async fn call<T: Serialize, F: Future<Output = RoleResult<T>>>(
        &self,
        node: &AgentNode,
        model: &ModelId,
        work: &str,
        stop: Option<&CancellationToken>,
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
        let result = self.wait(stop, result).await;
        let tokens = match &result {
            Ok((_, t)) => *t,
            Err(OrchestratorError::Role(e)) => e.usage,
            _ => TokenUsage::default(),
        };
        self.charge(tokens, 0).await?;
        match result {
            Ok((value, _)) => {
                let encoded = serde_json::to_value(&value).unwrap_or_default();
                let summary = ["rationale", "reason", "instruction", "reply"]
                    .iter()
                    .find_map(|key| encoded.get(*key).and_then(|v| v.as_str()))
                    .or_else(|| encoded.as_str())
                    .unwrap_or("调用完成")
                    .to_owned();
                self.role_event(node, model, RoleStatus::Completed, summary.clone(), tokens)
                    .await?;
                if self.memory_enabled().await {
                    self.runner
                        .store
                        .memory_evidence(self.task, "agent_statement", &encoded.to_string())
                        .await?;
                }
                Ok(value)
            }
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

    async fn process_chat(&self) -> Result<()> {
        let _guard = self.chat_lock.lock().await;
        for node in self.runner.store.agents(self.task).await? {
            // A waiting controller services its own addressed messages with
            // the full executor. Do not race that loop with a reply-only call.
            if node.id == self.root || node.status == AgentStatus::Waiting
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
                self.call(
                    &node,
                    &binding.model,
                    "处理用户消息",
                    None,
                    crate::chat::respond_pending(
                        &self.runner.store,
                        self.task,
                        node.id,
                        &binding.client,
                        &binding.model,
                    ),
                )
                .await?;
            }
        }
        Ok(())
    }
    async fn quality_node(&self) -> Result<AgentNode> {
        let mut slot = self.qa_node.lock().await;
        if let Some(node) = &*slot {
            return Ok(node.clone());
        }
        let node = AgentNode {
            id: AgentId::new(),
            task_id: self.task,
            parent_id: None,
            role: AgentRole::QualityGate,
            model_binding: None,
            title: "独立质检".into(),
            instruction: "独立核对实际交付和检查结果".into(),
            verification: None,
            status: AgentStatus::Running,
            result: String::new(),
        };
        self.save_node(&node).await?;
        *slot = Some(node.clone());
        Ok(node)
    }
}
