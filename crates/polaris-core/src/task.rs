use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
#[ts(as = "Uuid")]
pub struct TaskId(pub Uuid);

impl TaskId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for TaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Halted,
    Succeeded,
    Failed,
    Aborted,
}

/// The latest unseen user-facing result. A stop or failure may have no message.
/// The revision changes even when two successive runs have the same status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UnreadOutcome {
    pub revision: Uuid,
    pub message_id: Option<Uuid>,
}

/// The role that created an independent execution context. User-created tasks
/// have no owner; a child task's own root assistant still has no role parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TaskOwner {
    pub task_id: TaskId,
    pub agent_id: super::AgentId,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskState {
    pub id: TaskId,
    pub status: TaskStatus,
    pub goal_id: super::GoalId,
}
