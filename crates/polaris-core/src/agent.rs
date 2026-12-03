use crate::{AgentRole, Verification, RoleSettings, TaskId};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
#[ts(as = "Uuid")]
pub struct AgentId(pub Uuid);
impl AgentId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}
impl Default for AgentId {
    fn default() -> Self {
        Self::new()
    }
}
impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Pending,
    Running,
    Waiting,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentNode {
    pub id: AgentId,
    pub task_id: TaskId,
    pub parent_id: Option<AgentId>,
    pub role: AgentRole,
    pub model_binding: Option<RoleSettings>,
    pub title: String,
    pub instruction: String,
    pub verification: Option<Verification>,
    pub status: AgentStatus,
    pub result: String,
}
