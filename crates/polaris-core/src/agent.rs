use crate::{AgentRole, RoleSettings, TaskId, Verification};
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
    /// Suspended awaiting asynchronous mailbox events (legacy `"waiting"` maps here).
    #[serde(alias = "waiting")]
    Idle,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_agent_node_waiting_json_deserializes_as_idle_and_ignores_wait_fields() {
        let id = AgentId::new();
        let task_id = TaskId::new();
        let raw = serde_json::json!({
            "id": id,
            "task_id": task_id,
            "parent_id": null,
            "role": "executor",
            "model_binding": null,
            "title": "Worker",
            "instruction": "Inspect code",
            "verification": null,
            "status": "waiting",
            "wait_reason": "subtasks",
            "wait_target": "Child A",
            "result": ""
        });
        let parsed: AgentNode = serde_json::from_value(raw).expect("legacy AgentNode JSON");
        assert_eq!(parsed.id, id);
        assert_eq!(parsed.task_id, task_id);
        assert_eq!(parsed.status, AgentStatus::Idle);
    }

    #[test]
    fn idle_status_roundtrips_cleanly() {
        let encoded = serde_json::to_string(&AgentStatus::Idle).unwrap();
        assert_eq!(encoded, "\"idle\"");
        let decoded: AgentStatus = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, AgentStatus::Idle);
        let legacy: AgentStatus = serde_json::from_str("\"waiting\"").unwrap();
        assert_eq!(legacy, AgentStatus::Idle);
    }
}
