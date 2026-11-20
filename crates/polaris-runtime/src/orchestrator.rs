//! Dynamic command tree with independent, speculative quality monitoring.
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{future::BoxFuture, stream::FuturesUnordered, StreamExt};
use polaris_core::*;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::executor::{DelegatedTask, ExecutionCheckpoint, Executor};

mod execution;
mod supervision;
use crate::git::{ChildWorkspace, GitOps};
use crate::llm::{LlmClient, ModelId, TokenUsage};
use crate::qa::{QaOutcome, QualityGate};
use crate::roles::{Assistant, DeviationAnalyzer, RoleError, RoleResult, TechDirector};
use crate::sandbox::{Sandbox, SandboxConfig};
use crate::store::Store;
use crate::telemetry::{RuleConfig, Telemetry};

#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error(transparent)]
    Git(#[from] crate::git::GitError),
    #[error(transparent)]
    Telemetry(#[from] crate::telemetry::TelemetryError),
    #[error(transparent)]
    Role(#[from] RoleError),
    #[error("task cancelled")]
    Cancelled,
    #[error("task budget exhausted")]
    BudgetExhausted,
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
    pub rule_config: RuleConfig,
    pub supervisor_every_n_steps: u64,
    pub checkpoint_every_n_steps: u64,
    pub max_revisions: Option<u64>,
    pub executor: RoleClient,
    pub assistant: RoleClient,
    pub quality_gate: RoleClient,
    pub tech_director: RoleClient,
    pub sandbox: SandboxConfig,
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
    pub branch: String,
    pub steps: u64,
    pub usage: BudgetUsage,
    pub qa: Option<QaOutcome>,
    pub final_sha: Option<String>,
}
#[derive(Clone)]
pub struct Orchestrator {
    store: Arc<Store>,
    config: OrchestratorConfig,
    cancel: Arc<AtomicBool>,
    memory: Option<Arc<crate::memory::MemoryService>>,
}
#[derive(Clone, Default)]
pub struct CancelHandle {
    flag: Arc<AtomicBool>,
}
impl CancelHandle {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}
impl Orchestrator {
    pub fn new(store: Arc<Store>, config: OrchestratorConfig) -> Self {
        Self {
            store,
            config,
            cancel: Arc::new(AtomicBool::new(false)),
            memory: None,
        }
    }
    pub fn with_memory(mut self, memory: Arc<crate::memory::MemoryService>) -> Self {
        self.memory = Some(memory);
        self
    }
    pub fn with_workers(
        mut self,
        executor: RoleClient,
        technical: RoleClient,
        quality: RoleClient,
    ) -> Self {
        self.config.executor = executor;
        self.config.tech_director = technical;
        self.config.quality_gate = quality;
        self
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            flag: self.cancel.clone(),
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
    fn client(&self, task: TaskId, node: &AgentNode) -> Arc<dyn LlmClient> {
        let inner = self.binding(node.role).client.clone();
        let inner = self
            .memory
            .as_ref()
            .map(|m| m.client(inner.clone(), task, node.role))
            .unwrap_or(inner);
        crate::chat::scoped_client(inner, self.store.clone(), task, node.id)
    }
    pub async fn prepare(&self, text: String, dod: DefinitionOfDone) -> Result<TaskId> {
        let goal = Goal {
            id: GoalId::new(),
            text,
            dod,
        };
        self.store.put_goal(&goal).await?;
        let id = TaskId::new();
        let task = TaskState {
            id,
            goal_id: goal.id,
            status: TaskStatus::Running,
            branch: format!("polaris/{}/root", id),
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
                title: "助理".into(),
                instruction: goal.text,
                dod: goal.dod,
                status: AgentStatus::Pending,
                branch: task.branch,
                result: String::new(),
            })
            .await?;
        self.store.put_progress(id, 0, 0, 0, 0).await?;
        Ok(id)
    }
    pub async fn run(&self, text: String, dod: DefinitionOfDone) -> Result<RunReport> {
        let id = self.prepare(text, dod).await?;
        self.run_prepared(id).await
    }
    pub async fn run_prepared(&self, id: TaskId) -> Result<RunReport> {
        self.run_prepared_with_planning(id, Instant::now(), TokenUsage::default())
            .await
    }

    pub async fn run_prepared_with_planning(
        &self,
        id: TaskId,
        started: Instant,
        planning_usage: TokenUsage,
    ) -> Result<RunReport> {
        let (task, _) = self.store.get_task(id).await?;
        let goal = self.store.get_goal(task.goal_id).await?;
        let root = self
            .store
            .agents(id)
            .await?
            .into_iter()
            .find(|n| n.role == AgentRole::Assistant && n.parent_id.is_none())
            .ok_or_else(|| RoleError::new("task has no assistant"))?;
        let run = Arc::new(RunContext {
            runner: self.clone(),
            task: id,
            goal,
            started,
            usage: Mutex::new(BudgetUsage::default()),
            events: Mutex::new(Telemetry::new(
                id,
                self.store.last_event_seq(id).await?,
                self.config.rule_config,
            )),
            chat_lock: Mutex::new(()),
            qa_node: Mutex::new(None),
            last_qa: Mutex::new(None),
            reviews_active: Arc::new(AtomicUsize::new(0)),
        });
        if planning_usage.total() > 0 {
            run.charge(planning_usage, 0).await?;
        }
        if run.memory_enabled().await {
            self.store
                .memory_evidence(
                    id,
                    "user_statement",
                    &serde_json::to_string(&run.goal).unwrap_or_default(),
                )
                .await?;
        }
        let git = GitOps::new(&self.config.workspace);
        let result = async {
            run.check_budget().await?;
            git.init_or_open_branch(&task.branch)?;
            git.checkpoint("polaris: task baseline")?;
            run.node(root, self.config.workspace.clone()).await
        }
        .await;
        while run.reviews_active.load(Ordering::SeqCst) > 0 {
            tokio::task::yield_now().await;
        }
        let (status, final_sha) = match &result {
            Ok(_) => (TaskStatus::Succeeded, Some(git.head_sha()?)),
            Err(OrchestratorError::Cancelled) => (TaskStatus::Aborted, None),
            Err(OrchestratorError::BudgetExhausted) => (TaskStatus::Halted, None),
            Err(_) => (TaskStatus::Failed, None),
        };
        self.store.finish_task_and_pending_chat(id, status).await?;
        // Dropping structured child/review futures cancels the entire subtree. Persist that state.
        for mut node in self.store.agents(id).await? {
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
        if run.memory_enabled().await {
            self.store
                .memory_evidence(id, "task_outcome", &format!("status={status:?}"))
                .await?;
            self.store.memory_enqueue(id).await?;
        }
        let usage = *run.usage.lock().await;
        let report = RunReport {
            task_id: id,
            status,
            branch: task.branch,
            steps: usage.steps,
            usage,
            qa: run.last_qa.lock().await.clone(),
            final_sha,
        };
        match result {
            Err(
                e @ (OrchestratorError::Store(_)
                | OrchestratorError::Git(_)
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
    goal: Goal,
    started: Instant,
    usage: Mutex<BudgetUsage>,
    events: Mutex<Telemetry>,
    chat_lock: Mutex<()>,
    qa_node: Mutex<Option<AgentNode>>,
    last_qa: Mutex<Option<QaOutcome>>,
    reviews_active: Arc<AtomicUsize>,
}
struct Review {
    decision: Decision,
    user_seq: u64,
}
struct PendingReview {
    future: ReviewTask,
    sha: String,
    checkpoint: ExecutionCheckpoint,
}
struct ReviewTask(tokio::task::JoinHandle<Result<Review>>);
impl Future for ReviewTask {
    type Output = Result<Review>;
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match std::pin::Pin::new(&mut self.0).poll(cx) {
            std::task::Poll::Ready(Ok(result)) => std::task::Poll::Ready(result),
            std::task::Poll::Ready(Err(_)) => std::task::Poll::Ready(Err(RoleError::new(
                "quality task stopped unexpectedly",
            )
            .into())),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}
impl Drop for ReviewTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct ReviewLease(Arc<AtomicUsize>);
impl Drop for ReviewLease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
impl RunContext {
    async fn memory_enabled(&self) -> bool {
        if let Some(m) = &self.runner.memory {
            m.enabled_for(self.task).await
        } else {
            false
        }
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
        status: RoleStatus,
        summary: String,
        tokens: TokenUsage,
    ) -> Result<()> {
        self.emit(
            node.id,
            EventKind::RoleActivity {
                role: node.role,
                status,
                model: self.runner.binding(node.role).model.0.clone(),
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
    async fn wait<T, F: Future<Output = Result<T>>>(&self, future: F) -> Result<T> {
        let cancelled = async {
            loop {
                self.check_budget().await?;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            #[allow(unreachable_code)]
            Ok::<(), OrchestratorError>(())
        };
        tokio::select! { result = future => result, result = cancelled => { result?; Err(OrchestratorError::Cancelled) } }
    }
    async fn call<T: Serialize, F: Future<Output = RoleResult<T>>>(
        &self,
        node: &AgentNode,
        work: &str,
        future: F,
    ) -> Result<T> {
        self.check_budget().await?;
        self.role_event(
            node,
            RoleStatus::Running,
            work.into(),
            TokenUsage::default(),
        )
        .await?;
        let result = self
            .wait(async { future.await.map_err(OrchestratorError::Role) })
            .await;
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
                self.role_event(node, RoleStatus::Completed, summary.clone(), tokens)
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
                    RoleStatus::Failed,
                    crate::memory::scrub(&e.to_string()),
                    tokens,
                )
                .await?;
                Err(e)
            }
        }
    }
    async fn process_chat(&self) -> Result<()> {
        let _guard = self.chat_lock.lock().await;
        for node in self.runner.store.agents(self.task).await? {
            while self
                .runner
                .store
                .pending_chat(self.task, node.id)
                .await?
                .is_some()
            {
                let binding = self.runner.binding(node.role);
                self.call(
                    &node,
                    "处理用户消息",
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
            title: "独立质检".into(),
            instruction: "监控所有执行节点并独立验收".into(),
            dod: self.goal.dod.clone(),
            status: AgentStatus::Running,
            branch: String::new(),
            result: String::new(),
        };
        self.save_node(&node).await?;
        *slot = Some(node.clone());
        Ok(node)
    }
}
