use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{AgentRole, TaskId};

pub const TASK_ROLES: [AgentRole; 4] = [
    AgentRole::GoalKeeper,
    AgentRole::TechDirector,
    AgentRole::Executor,
    AgentRole::QualityGate,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "role", rename_all = "snake_case")]
pub enum ChatSender {
    User,
    Role(AgentRole),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Message,
    Reply,
    Tool,
    Handoff,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatMessage {
    pub id: Uuid,
    pub seq: u64,
    pub task_id: TaskId,
    pub timestamp: DateTime<Utc>,
    pub sender: ChatSender,
    pub recipients: Vec<AgentRole>,
    pub kind: ChatKind,
    pub content: String,
    pub reply_to: Option<Uuid>,
    pub deliveries: Vec<ChatDelivery>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatDelivery {
    pub role: AgentRole,
    pub status: DeliveryStatus,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Pending,
    Delivered,
    Failed,
}

pub fn message_recipients(
    recipients: Vec<AgentRole>,
    broadcast: bool,
    confirmation: Option<&str>,
) -> Result<Vec<AgentRole>, &'static str> {
    if broadcast {
        if confirmation != Some("YES") {
            return Err("向全体成员发送前需要输入 YES");
        }
        return Ok(TASK_ROLES.to_vec());
    }
    let mut unique = Vec::new();
    for role in recipients {
        if !unique.contains(&role) {
            unique.push(role);
        }
    }
    if unique.len() == TASK_ROLES.len() {
        return Err("请使用 @全体成员并输入 YES 确认");
    }
    if unique.is_empty() {
        unique.push(AgentRole::GoalKeeper);
    }
    Ok(unique)
}
