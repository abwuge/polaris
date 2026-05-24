use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use super::EventSeq;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
#[ts(as = "Uuid")]
pub struct CheckpointId(pub Uuid);

impl CheckpointId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for CheckpointId {
    fn default() -> Self {
        Self::new()
    }
}

/// A point we can roll the executor back to.
///
/// `git_sha` and `event_seq` together pin both the file state and the
/// telemetry stream — rollback truncates events past `event_seq` and resets
/// the working tree to `git_sha`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Checkpoint {
    pub id: CheckpointId,
    pub task_id: super::TaskId,
    pub created_at: DateTime<Utc>,
    pub git_sha: String,
    pub event_seq: EventSeq,
    pub completed_goals: Vec<String>,
    pub note: Option<String>,
}
