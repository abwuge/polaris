use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Executor,
    QualityGate,
    Assistant,
    TechDirector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RoleStatus {
    Running,
    Completed,
    Failed,
}

/// Monotonically increasing sequence number assigned by Telemetry.
///
/// Single source of truth for ordering. Decisions reference a specific
/// `EventSeq`; if the live stream has advanced beyond it the decision is
/// stale and must be re-evaluated rather than applied blindly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
#[ts(as = "u64")]
pub struct EventSeq(pub u64);

impl EventSeq {
    pub const ZERO: Self = Self(0);

    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

impl std::fmt::Display for EventSeq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// A single structured telemetry event.
///
/// Telemetry never summarises or reasons. It only extracts facts from
/// the executor's tool-call stream. Anything that requires semantic
/// judgement belongs to a downstream LLM role.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Event {
    pub seq: EventSeq,
    pub task_id: super::TaskId,
    pub agent_id: Option<super::AgentId>,
    pub timestamp: DateTime<Utc>,
    pub kind: EventKind,
    /// Verbatim "intent" string from the executor, if any. Never paraphrased.
    pub executor_intent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    AgentChanged {
        node: super::AgentNode,
    },
    RoleActivity {
        role: AgentRole,
        status: RoleStatus,
        model: String,
        summary: String,
        input_tokens: u32,
        output_tokens: u32,
        cached_input_tokens: Option<u32>,
    },
    ToolCall(ToolCall),
    /// Executor reported its own progress / self-assessment. Advisory only;
    /// completion authority lives in QA.
    SelfReport {
        step: u64,
        current_action: String,
        completed: Vec<String>,
        blocked: Option<String>,
        self_assessment: Option<String>,
    },
    /// Telemetry rule-engine fired (loop, stall, etc).
    AnomalySignal {
        rule: String,
        details: String,
    },
    /// Supervisor decision was applied to the executor.
    InterventionApplied {
        decision_id: Uuid,
    },
    /// Checkpoint was created at this seq.
    CheckpointCreated {
        checkpoint_id: super::CheckpointId,
    },
    /// Executor finished (graceful or otherwise).
    ExecutorExited {
        exit_code: i32,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ToolCall {
    pub tool: String,
    pub file: Option<String>,
    pub command: Option<String>,
    pub lines_changed: Option<u32>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}
