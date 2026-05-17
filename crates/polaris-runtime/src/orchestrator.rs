//! Orchestrator — drives the v0.1 task loop.
//!
//! Owns the state machine that turns a Goal into a sequence of
//! Executor steps, runs Supervisor evaluations every N events, applies
//! interventions, takes checkpoints, watches the budget, and at the end
//! hands off to QA for completion judgement. Every state change is
//! committed to the [`Store`] before being acted on so a crash can be
//! resumed from the event log.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use polaris_core::{
    Budget, BudgetUsage, Checkpoint, CheckpointId, DefinitionOfDone, EventKind, Goal, GoalId,
    InterventionLevel, TaskId, TaskState, TaskStatus,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::executor::Executor;
use crate::git::GitOps;
use crate::llm::{LlmClient, ModelId};
use crate::qa::{QaOutcome, QualityGate};
use crate::sandbox::{Sandbox, SandboxConfig};
use crate::store::Store;
use crate::supervisor::Supervisor;
use crate::telemetry::{RuleConfig, Telemetry};

#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error(transparent)]
    Git(#[from] crate::git::GitError),
    #[error(transparent)]
    Sandbox(#[from] crate::sandbox::SandboxError),
    #[error(transparent)]
    Telemetry(#[from] crate::telemetry::TelemetryError),
    #[error(transparent)]
    Supervisor(#[from] crate::supervisor::SupervisorError),
    #[error(transparent)]
    Executor(#[from] crate::executor::ExecutorError),
    #[error(transparent)]
    Qa(#[from] crate::qa::QaError),
}

pub type Result<T> = std::result::Result<T, OrchestratorError>;

/// Per-role LLM bundle. Roles can use different providers/models entirely.
pub struct RoleClient {
    pub client: Arc<dyn LlmClient>,
    pub model: ModelId,
}

pub struct OrchestratorConfig {
    pub workspace: PathBuf,
    pub budget: Budget,
    pub rule_config: RuleConfig,
    pub supervisor_every_n_steps: u64,
    pub checkpoint_every_n_steps: u64,
    /// Optional override path for the supervisor prompt template. When
    /// `None`, the prompt bundled in the binary is used.
    pub supervisor_prompt_override: Option<PathBuf>,

    pub executor: RoleClient,
    pub supervisor: RoleClient,
    pub qa: RoleClient,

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
        }
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            flag: self.cancel.clone(),
        }
    }

    pub async fn run(&self, goal_text: String, dod: DefinitionOfDone) -> Result<RunReport> {
        let goal = Goal {
            id: GoalId::new(),
            text: goal_text.clone(),
            dod: dod.clone(),
        };
        self.store.put_goal(&goal).await?;

        let task_id = TaskId::new();
        let branch = format!("polaris/{}", short(&task_id.0.to_string()));
        let task = TaskState {
            id: task_id,
            status: TaskStatus::Running,
            goal_id: goal.id,
            branch: branch.clone(),
        };
        self.store
            .put_task(&task, &self.config.workspace.display().to_string())
            .await?;
        self.store
            .put_progress(task_id, 0, 0, 0, 0)
            .await?;

        let git = GitOps::new(&self.config.workspace);
        git.init_or_open_branch(&branch)?;

        let sandbox = Sandbox::new(self.config.sandbox.clone());
        let mut supervisor = Supervisor::new(
            self.config.supervisor.client.clone(),
            self.config.supervisor.model.clone(),
        );
        if let Some(p) = &self.config.supervisor_prompt_override {
            supervisor = supervisor.with_template_path(p.clone());
        }
        let qa = QualityGate::new(
            self.config.qa.client.clone(),
            self.config.qa.model.clone(),
        );

        let mut executor = Executor::new(
            self.config.executor.client.clone(),
            self.config.executor.model.clone(),
            sandbox,
            goal_text.clone(),
            dod.criteria.clone(),
        );
        let mut telemetry = Telemetry::new(
            task_id,
            self.store.last_event_seq(task_id).await?,
            self.config.rule_config,
        );

        let started = Instant::now();
        let mut usage = BudgetUsage::default();
        let mut steps_since_checkpoint = 0u64;
        let mut steps_since_supervisor = 0u64;
        let mut last_done_summary: Option<String> = None;
        let mut halt_reason: Option<&'static str> = None;

        loop {
            if self.cancel.load(Ordering::SeqCst) {
                halt_reason = Some("user_cancelled");
                break;
            }
            if usage.exhausted(&self.config.budget) {
                halt_reason = Some("budget_exhausted");
                break;
            }

            let line = match executor.step().await {
                Ok(l) => l,
                Err(e) => {
                    warn!("executor step failed: {e}");
                    halt_reason = Some("executor_error");
                    break;
                }
            };
            let exec_usage = executor.take_usage();
            usage.tokens_used += exec_usage.total() as u64;

            let emit = telemetry.ingest_line(&line)?;
            for ev in &emit.events {
                self.store.append_event(ev).await?;
            }

            usage.steps += 1;
            usage.wall_clock_secs = started.elapsed().as_secs();
            steps_since_checkpoint += 1;
            steps_since_supervisor += 1;
            self.publish_progress(task_id, &usage).await;

            // Check for executor "done"
            for ev in &emit.events {
                if let EventKind::ExecutorExited { reason, .. } = &ev.kind {
                    last_done_summary = Some(reason.clone());
                }
            }
            if last_done_summary.is_some() {
                info!("executor signalled done at step {}", usage.steps);
                break;
            }

            // Periodic checkpoint
            if steps_since_checkpoint >= self.config.checkpoint_every_n_steps {
                let sha = git.checkpoint(&format!("checkpoint @ step {}", usage.steps))?;
                let cp = Checkpoint {
                    id: CheckpointId::new(),
                    task_id,
                    created_at: chrono::Utc::now(),
                    git_sha: sha,
                    event_seq: telemetry.next_seq(),
                    completed_goals: vec![],
                    note: None,
                };
                self.store.put_checkpoint(&cp).await?;
                steps_since_checkpoint = 0;
            }

            // Periodic supervisor pass
            if steps_since_supervisor >= self.config.supervisor_every_n_steps {
                steps_since_supervisor = 0;
                let recent = self.store.recent_events(task_id, 30).await?;
                let last_decision = self.store.last_decision(task_id).await?;
                match supervisor
                    .evaluate(task_id, &goal, &recent, last_decision.as_ref())
                    .await
                {
                    Ok((decision, sup_usage)) => {
                        usage.tokens_used += sup_usage.total() as u64;
                        self.publish_progress(task_id, &usage).await;
                        self.store.put_decision(&decision).await?;
                        info!(
                            level = ?decision.level,
                            confidence = decision.confidence,
                            "supervisor decision: {}",
                            decision.rationale
                        );
                        match decision.level {
                            InterventionLevel::Allow => {}
                            InterventionLevel::Remind | InterventionLevel::Correct => {
                                if let Some(instr) = decision.instruction.clone() {
                                    executor.inject_intervention(instr);
                                }
                            }
                            InterventionLevel::Terminate => {
                                halt_reason = Some("supervisor_terminate");
                                break;
                            }
                        }
                    }
                    Err(e) => warn!("supervisor cycle failed (skipping): {e}"),
                }
            }
        }

        // Final checkpoint regardless of outcome
        let final_sha = match git.checkpoint(&format!(
            "final @ step {} ({})",
            usage.steps,
            halt_reason.unwrap_or("done")
        )) {
            Ok(sha) => Some(sha),
            Err(e) => {
                warn!("final checkpoint failed: {e}");
                None
            }
        };

        // QA pass — only if executor signalled done. Otherwise mark halted.
        let (status, qa_outcome) = match (last_done_summary, halt_reason) {
            (Some(summary), _) => {
                let sandbox_for_qa = Sandbox::new(self.config.sandbox.clone());
                let outcome = qa
                    .evaluate(task_id, &goal_text, &dod, &sandbox_for_qa, &summary)
                    .await?;
                let s = if outcome.passed {
                    TaskStatus::Succeeded
                } else {
                    TaskStatus::Failed
                };
                (s, Some(outcome))
            }
            (None, Some("user_cancelled")) => (TaskStatus::Aborted, None),
            (None, _) => (TaskStatus::Halted, None),
        };
        self.store.set_task_status(task_id, status).await?;
        self.publish_progress(task_id, &usage).await;

        Ok(RunReport {
            task_id,
            status,
            branch,
            steps: usage.steps,
            usage,
            qa: qa_outcome,
            final_sha,
        })
    }

    async fn publish_progress(&self, task_id: TaskId, usage: &BudgetUsage) {
        let pct = usage.pct_of(&self.config.budget);
        if let Err(e) = self
            .store
            .put_progress(
                task_id,
                usage.steps,
                usage.tokens_used,
                usage.wall_clock_secs,
                pct,
            )
            .await
        {
            warn!("progress publish failed: {e}");
        }
    }
}

fn short(s: &str) -> String {
    s.chars().take(8).collect()
}
