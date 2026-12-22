use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Executor,
    /// Retained for read-only deserialization of historical tasks.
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

/// Lifetime totals of persisted business-model telemetry. An event can
/// represent several attempts/compaction calls; this is not a provider bill.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RecordedUsage {
    pub metered_events: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub input_tokens_without_cache_breakdown: u64,
}

impl RecordedUsage {
    pub fn observe(&mut self, kind: &EventKind) {
        if let EventKind::RoleActivity { input_tokens, output_tokens, cached_input_tokens, .. } = kind {
            let input = u64::from(*input_tokens);
            let output = u64::from(*output_tokens);
            if input == 0 && output == 0 { return; }
            self.metered_events += 1;
            self.input_tokens += input;
            self.output_tokens += output;
            match cached_input_tokens {
                Some(cached) => self.cached_input_tokens += u64::from(*cached).min(input),
                None => self.input_tokens_without_cache_breakdown += input,
            }
        }
    }
}

/// Task-local usage history. Excludes the activity summary, executor intent
/// and all other conversation content.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelUsageReceipt {
    pub seq: EventSeq,
    pub timestamp: DateTime<Utc>,
    pub role: AgentRole,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model_binding: Option<super::RoleSettings>,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cached_input_tokens: Option<u32>,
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
    TaskTitleChanged {
        title: String,
    },
    AgentChanged {
        node: super::AgentNode,
    },
    RoleActivity {
        role: AgentRole,
        status: RoleStatus,
        model: String,
        /// The actual connection and effort selected for this usage, when
        /// known. A role's next request can use a different assignment.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        model_binding: Option<super::RoleSettings>,
        summary: String,
        input_tokens: u32,
        output_tokens: u32,
        cached_input_tokens: Option<u32>,
    },
    /// Historical review event. Retained for read-only deserialization of historical tasks.
    QualityReview {
        subject: super::AgentId,
        passed: bool,
        reason: String,
        criteria: Vec<String>,
        checks: Vec<String>,
        evidence: Vec<String>,
    },
    ToolCall(ToolCall),
    /// Executor reported its own progress / self-assessment checkpoint.
    SelfReport {
        step: u64,
        current_action: String,
        completed: Vec<String>,
        blocked: Option<String>,
        self_assessment: Option<String>,
    },
    /// Executor finished (graceful or otherwise).
    ExecutorExited {
        exit_code: i32,
        reason: String,
    },
    /// Outcome of merging a completed child's isolated worktree back into its parent.
    ChildMerged {
        child_id: super::AgentId,
        merged: bool,
        conflict_files: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ToolCall {
    pub tool: String,
    pub file: Option<String>,
    pub command: Option<String>,
    pub lines_changed: Option<u32>,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub timeout: Option<crate::CommandTimeout>,
    pub error: Option<String>,
    /// Actual executed run's required-check flag; absent for other/old calls.
    #[serde(default)]
    pub required: Option<bool>,
}

#[cfg(test)]
mod usage_tests {
    use super::*;
    #[test]
    fn lifetime_usage_preserves_unknown_cache_breakdown_and_uses_u64_totals() {
        let mut usage = RecordedUsage::default();
        for (input, output, cached) in [(0,0,None), (u32::MAX,7,Some(100)), (u32::MAX,11,None), (10,0,Some(20))] {
            usage.observe(&EventKind::RoleActivity {
                role: AgentRole::Assistant, status: RoleStatus::Completed,
                model: "test".into(), model_binding: None, summary: String::new(),
                input_tokens: input, output_tokens: output, cached_input_tokens: cached,
            });
        }
        assert_eq!(usage.metered_events,3);
        assert_eq!(usage.input_tokens,2*u64::from(u32::MAX)+10);
        assert_eq!(usage.output_tokens,18);
        assert_eq!(usage.cached_input_tokens,110);
        assert_eq!(usage.input_tokens_without_cache_breakdown,u64::from(u32::MAX));
    }
}
