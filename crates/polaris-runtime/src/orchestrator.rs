//! Task execution with isolated quality, project, and technical leads.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use polaris_core::{
    AgentRole, Budget, BudgetUsage, Checkpoint, CheckpointId, DefinitionOfDone, DeviationLevel,
    EventKind, Goal, GoalId, InterventionLevel, RoleStatus, TaskId, TaskState, TaskStatus,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::executor::Executor;
use crate::git::GitOps;
use crate::llm::{LlmClient, ModelId, TokenUsage};
use crate::qa::{QaOutcome, QualityGate};
use crate::roles::{
    DeviationAnalyzer, DeviationReport, GoalKeeper, RoleError, RoleResult, TechDirector,
};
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
}

pub type Result<T> = std::result::Result<T, OrchestratorError>;

pub struct RoleClient {
    pub client: Arc<dyn LlmClient>,
    pub model: ModelId,
}

pub struct OrchestratorConfig {
    pub workspace: PathBuf,
    pub budget: Budget,
    pub context: polaris_core::ContextSettings,
    pub rule_config: RuleConfig,
    pub supervisor_every_n_steps: u64,
    pub checkpoint_every_n_steps: u64,
    pub max_revisions: Option<u64>,
    pub executor: RoleClient,
    pub goal_keeper: RoleClient,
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
            memory: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_memory(mut self, memory: Arc<crate::memory::MemoryService>) -> Self {
        self.memory = Some(memory);
        self
    }

    fn role_client(
        &self,
        task: TaskId,
        role: AgentRole,
        client: &Arc<dyn LlmClient>,
    ) -> Arc<dyn LlmClient> {
        let client = self
            .memory
            .as_ref()
            .map(|m| m.client(client.clone(), task, role))
            .unwrap_or_else(|| client.clone());
        crate::chat::scoped_client(client, self.store.clone(), task, role)
    }

    async fn memory_enabled(&self, task: TaskId) -> bool {
        if let Some(memory) = &self.memory {
            memory.enabled_for(task).await
        } else {
            false
        }
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            flag: self.cancel.clone(),
        }
    }

    /// Commit task identity before handing it to a background worker.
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
            status: TaskStatus::Running,
            goal_id: goal.id,
            branch: format!("polaris/{}", &id.0.to_string()[..8]),
        };
        self.store
            .put_task(&task, &self.config.workspace.display().to_string())
            .await?;
        self.store.put_progress(id, 0, 0, 0, 0).await?;
        Ok(id)
    }

    pub async fn run(&self, text: String, dod: DefinitionOfDone) -> Result<RunReport> {
        let id = self.prepare(text, dod).await?;
        self.run_prepared(id).await
    }

    pub async fn run_prepared(&self, id: TaskId) -> Result<RunReport> {
        let result = self.run_inner(id).await;
        if let Err(error) = &result {
            let status = match error {
                OrchestratorError::Cancelled => TaskStatus::Aborted,
                OrchestratorError::BudgetExhausted => TaskStatus::Halted,
                _ => TaskStatus::Failed,
            };
            self.store.finish_task_and_pending_chat(id, status).await?;
        }
        if self.memory_enabled(id).await {
            let _ = self
                .store
                .memory_evidence(
                    id,
                    "task_outcome",
                    &format!(
                        "status={:?}",
                        self.store.get_task(id).await.map(|(t, _)| t.status).ok()
                    ),
                )
                .await;
            let _ = self.store.memory_enqueue(id).await;
        }
        result
    }

    async fn run_inner(&self, task_id: TaskId) -> Result<RunReport> {
        let (task, _) = self.store.get_task(task_id).await?;
        let goal = self.store.get_goal(task.goal_id).await?;
        if self.memory_enabled(task_id).await {
            let _ = self
                .store
                .memory_evidence(
                    task_id,
                    "user_statement",
                    &serde_json::to_string(&goal).unwrap_or_default(),
                )
                .await;
        }
        let git = GitOps::new(&self.config.workspace);
        git.init_or_open_branch(&task.branch)?;
        let baseline = git.checkpoint("polaris: task baseline")?;
        let qa = QualityGate::new(
            self.role_client(
                task_id,
                AgentRole::QualityGate,
                &self.config.quality_gate.client,
            ),
            self.config.quality_gate.model.clone(),
        )
        .with_chat(self.store.clone());
        let qa = if let Some(memory) = &self.memory {
            qa.with_memory(memory.clone())
        } else {
            qa
        };
        let analyzer = DeviationAnalyzer::new(
            self.role_client(
                task_id,
                AgentRole::QualityGate,
                &self.config.quality_gate.client,
            ),
            self.config.quality_gate.model.clone(),
        );
        let keeper = GoalKeeper::new(
            self.role_client(
                task_id,
                AgentRole::GoalKeeper,
                &self.config.goal_keeper.client,
            ),
            self.config.goal_keeper.model.clone(),
        );
        let director = TechDirector::new(
            self.role_client(
                task_id,
                AgentRole::TechDirector,
                &self.config.tech_director.client,
            ),
            self.config.tech_director.model.clone(),
        );
        let mut executor = Executor::new(
            self.role_client(task_id, AgentRole::Executor, &self.config.executor.client),
            self.config.executor.model.clone(),
            Sandbox::new(self.config.sandbox.clone()),
            goal.text.clone(),
            goal.dod.criteria.clone(),
        )
        .with_context(
            self.config.context.clone(),
            self.config.executor.client.clone(),
        );
        let mut telemetry = Telemetry::new(
            task_id,
            self.store.last_event_seq(task_id).await?,
            self.config.rule_config,
        );
        let started = Instant::now();
        let mut usage = BudgetUsage::default();
        let mut revisions = 0;
        let mut qa_outcome = None;
        let mut success_sha = None;
        let mut status = TaskStatus::Halted;
        let sandbox_for_qa = Sandbox::new(self.config.sandbox.clone());

        loop {
            let chat_version = self.store.latest_user_message(task_id).await?;
            if self.cancel.load(Ordering::SeqCst) {
                status = TaskStatus::Aborted;
                break;
            }
            usage.wall_clock_secs = started.elapsed().as_secs();
            if usage.exhausted(&self.config.budget) {
                break;
            }

            let (line, _) = self
                .call_role(
                    task_id,
                    &mut telemetry,
                    &mut usage,
                    started,
                    AgentRole::Executor,
                    &self.config.executor.model,
                    "执行下一步",
                    async {
                        let result = executor.step().await;
                        let compacted = executor.take_context_changed();
                        if self.memory_enabled(task_id).await {
                            if let Some((observation, truncated)) = executor.latest_evidence() {
                                let _ = self
                                    .store
                                    .memory_evidence_bounded(
                                        task_id,
                                        "tool_observation",
                                        &observation,
                                        truncated,
                                    )
                                    .await;
                            }
                        }
                        let tokens = executor.take_usage();
                        result
                            .map(|line| ((line, compacted), tokens))
                            .map_err(|e| RoleError {
                                message: e.to_string(),
                                usage: tokens,
                            })
                    },
                    |(_, compacted)| {
                        if *compacted {
                            "执行步骤完成 · 已压缩较早的执行历史".into()
                        } else {
                            "执行步骤完成".into()
                        }
                    },
                )
                .await?;
            if let Some(evidence) = executor.latest_chat() {
                self.store
                    .role_message(
                        task_id,
                        AgentRole::Executor,
                        vec![AgentRole::QualityGate],
                        evidence.0,
                        evidence.1,
                        None,
                    )
                    .await?;
            }
            usage.steps += 1;
            let emit = telemetry.ingest_line(&line)?;
            let mut completion = None;
            let mut anomaly = false;
            for ev in emit.events {
                if let EventKind::ExecutorExited { reason, .. } = &ev.kind {
                    completion = Some(reason.clone());
                }
                if matches!(ev.kind, EventKind::AnomalySignal { .. }) {
                    anomaly = true;
                }
                self.store.append_event(&ev).await?;
            }
            self.publish_progress(task_id, &usage).await?;
            if usage.steps % self.config.checkpoint_every_n_steps.max(1) == 0
                || completion.is_some()
            {
                self.checkpoint(task_id, &mut telemetry, &git, usage.steps)
                    .await?;
            }

            let evidence = git.workspace_evidence(&baseline)?;
            let report = if let Some(summary) = &completion {
                let outcome = self
                    .call_role(
                        task_id,
                        &mut telemetry,
                        &mut usage,
                        started,
                        AgentRole::QualityGate,
                        &self.config.quality_gate.model,
                        "运行验收检查并核对代码",
                        qa.evaluate(
                            task_id,
                            &goal.text,
                            &goal.dod,
                            &sandbox_for_qa,
                            summary,
                            &evidence,
                        ),
                        |qa| {
                            format!(
                                "{}：{}",
                                if qa.passed {
                                    "验收通过"
                                } else {
                                    "需要补做"
                                },
                                qa.reason
                            )
                        },
                    )
                    .await?;
                let report = DeviationReport {
                    deviation: if outcome.passed {
                        DeviationLevel::None
                    } else {
                        DeviationLevel::Moderate
                    },
                    confidence: 1.0,
                    rationale: outcome.reason.clone(),
                    evidence: outcome
                        .check_results
                        .iter()
                        .map(|c| format!("{}: exit {}", c.command, c.exit_code))
                        .collect(),
                };
                qa_outcome = Some(outcome);
                report
            } else if anomaly || usage.steps % self.config.supervisor_every_n_steps.max(1) == 0 {
                let recent = self.store.recent_events(task_id, 40).await?;
                let recent = recent
                    .into_iter()
                    .filter(|e| !matches!(e.kind, EventKind::RoleActivity { .. }))
                    .collect::<Vec<_>>();
                let report = self
                    .call_role(
                        task_id,
                        &mut telemetry,
                        &mut usage,
                        started,
                        AgentRole::QualityGate,
                        &self.config.quality_gate.model,
                        "检查执行是否偏离目标",
                        analyzer.analyze(&goal, &recent, &evidence),
                        |report| report.rationale.clone(),
                    )
                    .await?;
                if report.deviation == DeviationLevel::None && !anomaly {
                    continue;
                }
                report
            } else {
                continue;
            };

            let last_decision = self.store.last_decision(task_id).await?;
            let applies_at = self.store.last_event_seq(task_id).await?;
            let acceptance = if completion.is_some() {
                qa_outcome.as_ref()
            } else {
                None
            };
            let mut decision = self
                .call_role(
                    task_id,
                    &mut telemetry,
                    &mut usage,
                    started,
                    AgentRole::GoalKeeper,
                    &self.config.goal_keeper.model,
                    if acceptance.is_some() {
                        "决定是否交付或补做"
                    } else {
                        "决定是否干预"
                    },
                    keeper.decide(
                        task_id,
                        &goal,
                        applies_at,
                        &report,
                        last_decision.as_ref(),
                        acceptance,
                    ),
                    |decision| decision.rationale.clone(),
                )
                .await?;

            self.store.put_decision(&decision).await?;
            self.store
                .role_message(
                    task_id,
                    AgentRole::GoalKeeper,
                    if matches!(
                        decision.level,
                        InterventionLevel::Remind | InterventionLevel::Correct
                    ) {
                        vec![AgentRole::TechDirector]
                    } else {
                        vec![]
                    },
                    polaris_core::ChatKind::Reply,
                    decision.rationale.clone(),
                    None,
                )
                .await?;

            if completion.is_some() && decision.level == InterventionLevel::Allow {
                // New guidance arriving during acceptance must be considered before delivery.
                if self.store.latest_user_message(task_id).await? != chat_version {
                    continue;
                }
                let sha = git.checkpoint(&format!(
                    "polaris: final @ step {} (Succeeded)",
                    usage.steps
                ))?;
                if self.cancel.load(Ordering::SeqCst) {
                    status = TaskStatus::Aborted;
                    break;
                }
                if !self
                    .store
                    .complete_task_after_chat(task_id, chat_version)
                    .await?
                {
                    continue;
                }
                success_sha = Some(sha);
                status = TaskStatus::Succeeded;
                break;
            }
            if decision.level == InterventionLevel::Terminate {
                status = if completion.is_some() {
                    TaskStatus::Failed
                } else {
                    TaskStatus::Halted
                };
                break;
            }
            if completion.is_some()
                && (self
                    .config
                    .max_revisions
                    .is_some_and(|max| revisions >= max)
                    || self
                        .config
                        .budget
                        .max_steps
                        .is_some_and(|max| usage.steps >= max))
            {
                status = TaskStatus::Failed;
                break;
            }
            if matches!(
                decision.level,
                InterventionLevel::Remind | InterventionLevel::Correct
            ) {
                let evidence = git.workspace_evidence(&baseline)?;
                let instruction = self
                    .call_role(
                        task_id,
                        &mut telemetry,
                        &mut usage,
                        started,
                        AgentRole::TechDirector,
                        &self.config.tech_director.model,
                        "生成修复步骤和验证方法",
                        director.direct(&goal, &decision, &report, &evidence, acceptance),
                        |s| s.clone(),
                    )
                    .await?;
                decision.instruction = Some(instruction.clone());
                self.store.put_decision(&decision).await?;
                self.store
                    .role_message(
                        task_id,
                        AgentRole::TechDirector,
                        vec![AgentRole::Executor],
                        polaris_core::ChatKind::Handoff,
                        instruction.clone(),
                        None,
                    )
                    .await?;
                executor.inject_intervention(instruction);
                let ev = telemetry.emit(
                    EventKind::InterventionApplied {
                        decision_id: decision.id.0,
                    },
                    None,
                );
                self.store.append_event(&ev).await?;
            }
            if completion.is_some() {
                revisions += 1;
            }
        }

        let final_sha = Some(match success_sha {
            Some(sha) => sha,
            None => git.checkpoint(&format!(
                "polaris: final @ step {} ({status:?})",
                usage.steps
            ))?,
        });
        usage.wall_clock_secs = started.elapsed().as_secs();
        if status != TaskStatus::Succeeded {
            self.store
                .finish_task_and_pending_chat(task_id, status)
                .await?;
        }
        self.publish_progress(task_id, &usage).await?;
        Ok(RunReport {
            task_id,
            status,
            branch: task.branch,
            steps: usage.steps,
            usage,
            qa: qa_outcome,
            final_sha,
        })
    }

    async fn checkpoint(
        &self,
        task_id: TaskId,
        telemetry: &mut Telemetry,
        git: &GitOps,
        steps: u64,
    ) -> Result<()> {
        let cp = Checkpoint {
            id: CheckpointId::new(),
            task_id,
            created_at: chrono::Utc::now(),
            git_sha: git.checkpoint(&format!("checkpoint @ step {steps}"))?,
            event_seq: telemetry.next_seq(),
            completed_goals: vec![],
            note: None,
        };
        self.store.put_checkpoint(&cp).await?;
        let event = telemetry.emit(
            EventKind::CheckpointCreated {
                checkpoint_id: cp.id,
            },
            None,
        );
        self.store.append_event(&event).await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_role<T, F, S>(
        &self,
        task_id: TaskId,
        telemetry: &mut Telemetry,
        usage: &mut BudgetUsage,
        started: Instant,
        role: AgentRole,
        model: &ModelId,
        work: &str,
        future: F,
        summary: S,
    ) -> Result<T>
    where
        T: Serialize,
        F: Future<Output = RoleResult<T>>,
        S: FnOnce(&T) -> String,
    {
        for role in polaris_core::TASK_ROLES {
            let binding = match role {
                AgentRole::Executor => &self.config.executor,
                AgentRole::GoalKeeper => &self.config.goal_keeper,
                AgentRole::QualityGate => &self.config.quality_gate,
                AgentRole::TechDirector => &self.config.tech_director,
            };
            if self.cancel.load(Ordering::SeqCst) {
                return Err(OrchestratorError::Cancelled);
            }
            if self.store.pending_chat(task_id, role).await?.is_none() {
                continue;
            }
            if usage.exhausted(&self.config.budget) {
                return Err(OrchestratorError::BudgetExhausted);
            }
            let chat = crate::chat::respond_pending(
                &self.store,
                task_id,
                role,
                &binding.client,
                &binding.model,
            );
            let wait_cancel = async {
                while !self.cancel.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            let timeout = self
                .config
                .budget
                .max_wall_clock_secs
                .map(|max| Duration::from_secs(max).saturating_sub(started.elapsed()))
                .unwrap_or(Duration::from_secs(90))
                .min(Duration::from_secs(90));
            let result = tokio::select! {
                value = tokio::time::timeout(timeout,chat) => value,
                _ = wait_cancel => return Err(OrchestratorError::Cancelled),
            };
            match result {
                Ok(Ok((_, tokens))) => usage.tokens_used += tokens.total() as u64,
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => {
                    if let Some(message) = self.store.pending_chat(task_id, role).await? {
                        self.store
                            .finish_delivery(message.id, role, Some("角色回复超时，请重新发送"))
                            .await?;
                    }
                }
            }
            usage.wall_clock_secs = started.elapsed().as_secs();
            self.publish_progress(task_id, usage).await?;
        }
        if self.cancel.load(Ordering::SeqCst) {
            return Err(OrchestratorError::Cancelled);
        }
        let remaining = self
            .config
            .budget
            .max_wall_clock_secs
            .map(|max| Duration::from_secs(max).saturating_sub(started.elapsed()));
        if self
            .config
            .budget
            .max_tokens
            .is_some_and(|max| usage.tokens_used >= max)
            || remaining.is_some_and(|time| time.is_zero())
        {
            return Err(OrchestratorError::BudgetExhausted);
        }
        self.role_event(
            telemetry,
            role,
            RoleStatus::Running,
            model,
            work.into(),
            TokenUsage::default(),
        )
        .await?;
        let cancellation = async {
            loop {
                if self.cancel.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let deadline = async {
            match remaining {
                Some(time) => tokio::time::sleep(time).await,
                None => std::future::pending::<()>().await,
            }
        };
        let result = tokio::select! {
            result = future => result.map_err(OrchestratorError::Role),
            _ = cancellation => Err(OrchestratorError::Cancelled),
            _ = deadline => Err(OrchestratorError::BudgetExhausted),
        };
        let tokens = match &result {
            Ok((_, tokens)) => *tokens,
            Err(OrchestratorError::Role(e)) => e.usage,
            _ => TokenUsage::default(),
        };
        usage.tokens_used += tokens.total() as u64;
        usage.wall_clock_secs = started.elapsed().as_secs();
        self.publish_progress(task_id, usage).await?;
        match result {
            Ok((value, _)) => {
                if self.memory_enabled(task_id).await {
                    let value_json = serde_json::to_value(&value).unwrap_or_default();
                    let kind = if value_json.get("check_results").is_some() {
                        "model_inference"
                    } else {
                        "agent_statement"
                    };
                    let _ = self
                        .store
                        .memory_evidence(task_id, kind, &value_json.to_string())
                        .await;
                }
                let text = summary(&value);
                if role == AgentRole::QualityGate {
                    self.store
                        .role_message(
                            task_id,
                            role,
                            vec![AgentRole::GoalKeeper, AgentRole::TechDirector],
                            polaris_core::ChatKind::Reply,
                            text.clone(),
                            None,
                        )
                        .await?;
                }
                self.role_event(telemetry, role, RoleStatus::Completed, model, text, tokens)
                    .await?;
                Ok(value)
            }
            Err(e) => {
                let label = match &e {
                    OrchestratorError::Cancelled => "任务已停止".into(),
                    OrchestratorError::BudgetExhausted => "任务预算已用完".into(),
                    _ => crate::memory::scrub(&e.to_string())
                        .chars()
                        .take(600)
                        .collect::<String>(),
                };
                self.role_event(telemetry, role, RoleStatus::Failed, model, label, tokens)
                    .await?;
                warn!(?role, "role call failed");
                Err(e)
            }
        }
    }

    async fn role_event(
        &self,
        telemetry: &mut Telemetry,
        role: AgentRole,
        status: RoleStatus,
        model: &ModelId,
        summary: String,
        tokens: TokenUsage,
    ) -> Result<()> {
        let ev = telemetry.emit(
            EventKind::RoleActivity {
                role,
                status,
                model: model.0.clone(),
                summary,
                input_tokens: tokens.input_tokens,
                output_tokens: tokens.output_tokens,
            },
            None,
        );
        self.store.append_event(&ev).await?;
        Ok(())
    }

    async fn publish_progress(&self, task_id: TaskId, usage: &BudgetUsage) -> Result<()> {
        self.store
            .put_progress(
                task_id,
                usage.steps,
                usage.tokens_used,
                usage.wall_clock_secs,
                usage.pct_of(&self.config.budget),
            )
            .await?;
        Ok(())
    }
}
