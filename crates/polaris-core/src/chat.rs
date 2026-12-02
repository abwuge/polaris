use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{AgentId, TaskId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "role", rename_all = "snake_case")]
pub enum ChatSender {
    User,
    Role(AgentId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Message,
    Reply,
    Delivery,
    Tool,
    Handoff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatQuoteSource {
    Message { message_id: Uuid },
    Goal,
    Result,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ChatQuote {
    pub source: ChatQuoteSource,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatMessage {
    pub id: Uuid,
    pub seq: u64,
    pub task_id: TaskId,
    pub timestamp: DateTime<Utc>,
    pub sender: ChatSender,
    pub recipients: Vec<AgentId>,
    pub kind: ChatKind,
    pub content: String,
    pub reply_to: Option<Uuid>,
    pub quote: Option<ChatQuote>,
    #[serde(default)]
    pub private: bool,
    pub deliveries: Vec<ChatDelivery>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatDelivery {
    pub role: AgentId,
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
    recipients: Vec<AgentId>,
    broadcast: bool,
    confirmation: Option<&str>,
    members: &[AgentId],
    root: AgentId,
) -> Result<Vec<AgentId>, &'static str> {
    if broadcast {
        if confirmation != Some("YES") {
            return Err("向全体成员发送前需要输入 YES");
        }
        return Ok(members.to_vec());
    }
    let mut unique = Vec::new();
    for id in recipients {
        if !members.contains(&id) {
            return Err("接收对象不属于这个任务");
        }
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    if members.len() > 1 && unique.len() == members.len() {
        return Err("请使用 @全体成员并输入 YES 确认");
    }
    if unique.is_empty() {
        unique.push(root);
    }
    Ok(unique)
}
