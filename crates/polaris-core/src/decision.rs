use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use super::EventSeq;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
#[ts(as = "Uuid")]
pub struct DecisionId(pub Uuid);

impl DecisionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for DecisionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Deviation severity reported by the Analyzer.
///
/// Pure description, not action — "how far off course" without "what to do".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviationLevel {
    None,
    Slight,
    Moderate,
    Severe,
}

/// Action selected by the Judge.
///
/// In unattended mode the bias is towards the lower-impact choices: missed
/// interventions cost one task, wrongful interventions can derail the whole
/// run with no human present to re-steer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InterventionLevel {
    /// No intervention. Default for unattended low-confidence calls.
    Allow,
    /// Soft nudge to the executor; does not force a direction change.
    Remind,
    /// Hard correction. Requires either a hard telemetry signal or
    /// high analyser confidence in unattended mode.
    Correct,
    /// Halt the executor. Reserved for loops / stalls / explicit user abort.
    Terminate,
}

/// A supervisor decision tied to a specific point in the event stream.
///
/// `applies_at` identifies the immutable evidence snapshot. New user guidance
/// invalidates pending decisions; speculative corrections restore that snapshot
/// before applying the instruction to the addressed node.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Decision {
    pub id: DecisionId,
    pub task_id: super::TaskId,
    pub agent_id: super::AgentId,
    pub applies_at: EventSeq,
    pub deviation: DeviationLevel,
    pub level: InterventionLevel,
    pub rationale: String,
    pub instruction: Option<String>,
    pub confidence: f32,
}
