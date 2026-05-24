use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
#[ts(as = "Uuid")]
pub struct GoalId(pub Uuid);

impl GoalId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for GoalId {
    fn default() -> Self {
        Self::new()
    }
}

/// The original goal as supplied by the user.
///
/// Once written to the Goal Store this is treated as immutable: no agent
/// has permission to mutate the contract. Users can amend goals out of
/// band, which causes a new `Goal` to be created.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Goal {
    pub id: GoalId,
    pub text: String,
    pub dod: DefinitionOfDone,
}

/// Acceptance criteria. v0.1 only supports user-provided DoD; auto-derivation
/// from the goal text comes later.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DefinitionOfDone {
    /// Human-readable acceptance criteria. QA evaluates these.
    pub criteria: Vec<String>,
    /// Optional shell commands that must exit 0 for the task to be complete.
    pub checks: Vec<String>,
}
