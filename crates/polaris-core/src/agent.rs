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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentWaitReason {
    Subtasks,
    PeerDiscovery,
    Merge,
    OwnedTask,
    QualityReview,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub wait_reason: Option<AgentWaitReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub wait_target: Option<String>,
    pub result: String,
}

impl AgentNode {
    pub fn set_waiting(&mut self, reason: AgentWaitReason, target: Option<String>) {
        self.status = AgentStatus::Waiting;
        self.wait_reason = Some(reason);
        self.wait_target = target.and_then(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
    }

    pub fn clear_waiting(&mut self, status: AgentStatus) {
        self.status = status;
        self.wait_reason = None;
        self.wait_target = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node() -> AgentNode {
        AgentNode {
            id: AgentId::new(),
            task_id: TaskId::new(),
            parent_id: None,
            role: AgentRole::Assistant,
            model_binding: None,
            title: "Assistant".into(),
            instruction: "Do work".into(),
            verification: None,
            status: AgentStatus::Running,
            wait_reason: None,
            wait_target: None,
            result: String::new(),
        }
    }

    #[test]
    fn legacy_agent_node_json_deserializes_without_wait_fields() {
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
            "result": ""
        });
        let parsed: AgentNode = serde_json::from_value(raw).expect("legacy AgentNode JSON");
        assert_eq!(parsed.id, id);
        assert_eq!(parsed.task_id, task_id);
        assert_eq!(parsed.status, AgentStatus::Waiting);
        assert_eq!(parsed.wait_reason, None);
        assert_eq!(parsed.wait_target, None);
    }

    #[test]
    fn set_waiting_and_clear_waiting_manage_fields_and_serialization() {
        let mut node = sample_node();

        let initial_json = serde_json::to_value(&node).expect("serialize initial node");
        assert!(initial_json.get("wait_reason").is_none());
        assert!(initial_json.get("wait_target").is_none());

        node.set_waiting(AgentWaitReason::PeerDiscovery, Some("  Scout A \n ".into()));
        assert_eq!(node.status, AgentStatus::Waiting);
        assert_eq!(node.wait_reason, Some(AgentWaitReason::PeerDiscovery));
        assert_eq!(node.wait_target.as_deref(), Some("Scout A"));

        let waiting_json = serde_json::to_value(&node).expect("serialize waiting node");
        assert_eq!(waiting_json["status"], "waiting");
        assert_eq!(waiting_json["wait_reason"], "peer_discovery");
        assert_eq!(waiting_json["wait_target"], "Scout A");

        node.set_waiting(AgentWaitReason::QualityReview, Some("   ".into()));
        assert_eq!(node.status, AgentStatus::Waiting);
        assert_eq!(node.wait_reason, Some(AgentWaitReason::QualityReview));
        assert_eq!(node.wait_target, None);

        let blank_target_json = serde_json::to_value(&node).expect("serialize blank target");
        assert_eq!(blank_target_json["wait_reason"], "quality_review");
        assert!(blank_target_json.get("wait_target").is_none());

        node.clear_waiting(AgentStatus::Running);
        assert_eq!(node.status, AgentStatus::Running);
        assert_eq!(node.wait_reason, None);
        assert_eq!(node.wait_target, None);

        let cleared_json = serde_json::to_value(&node).expect("serialize cleared node");
        assert_eq!(cleared_json["status"], "running");
        assert!(cleared_json.get("wait_reason").is_none());
        assert!(cleared_json.get("wait_target").is_none());
    }
}
