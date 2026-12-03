use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::TaskId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TodoSource {
    pub task_id: TaskId,
    pub message_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectTodo {
    pub id: Uuid,
    pub workspace: String,
    pub title: String,
    pub description: String,
    pub source: Option<TodoSource>,
    pub closed: bool,
}
