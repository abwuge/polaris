use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;

use crate::store::{Result, StoreError};
use crate::Store;

#[path = "activity.rs"]
mod activity;

const PAGE_SIZE: usize = 8;
const PAGE_BYTES: usize = 8_000;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ConversationCursor {
    seq: i64,
    offset: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ConversationAction {
    Search {
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: u32,
    },
    Read {
        task_id: TaskId,
        #[serde(default)]
        cursor: ConversationCursor,
        #[serde(default)]
        include_activity: bool,
    },
    FindActivity {
        query: String,
        #[serde(default)]
        offset: u32,
    },
    RecordTodo {
        id: uuid::Uuid,
        title: String,
        description: String,
        #[serde(default)]
        message_id: Option<uuid::Uuid>,
    },
    Send {
        task_id: TaskId,
        recipient: Option<AgentId>,
        content: String,
    },
}

pub(crate) type ChatDispatch = dyn Fn(TaskId) + Send + Sync;

pub(crate) struct ConversationAccess<'a> {
    pub store: &'a Store,
    pub current: TaskId,
    pub dispatch: Option<&'a ChatDispatch>,
}

impl ConversationAccess<'_> {
    pub async fn execute(&self, action: &ConversationAction) -> Result<Value> {
        match action {
            ConversationAction::Search { query, offset } => {
                self.store
                    .search_conversations(self.current, query, *offset)
                    .await
            }
            ConversationAction::FindActivity { query, offset } => {
                self.store
                    .find_project_activity(self.current, query, *offset)
                    .await
            }
            ConversationAction::Read {
                task_id,
                cursor,
                include_activity,
            } => {
                self.store
                    .read_conversation(*task_id, *cursor, *include_activity)
                    .await
            }
            ConversationAction::RecordTodo {
                id,
                title,
                description,
                message_id,
            } => {
                let (_, workspace) = self.store.get_task(self.current).await?;
                let todo = self
                    .store
                    .create_project_todo(polaris_core::ProjectTodo {
                        id: *id,
                        workspace,
                        title: self.store.redact(title).await,
                        description: self.store.redact(description).await,
                        source: Some(polaris_core::TodoSource {
                            task_id: self.current,
                            message_id: *message_id,
                        }),
                        closed: false,
                    })
                    .await?;
                Ok(json!({"status": "recorded", "todo": todo}))
            }
            ConversationAction::Send {
                task_id,
                recipient,
                content,
            } => {
                if *task_id == self.current {
                    return Err(StoreError::Invalid("请直接在当前对话中回复".into()));
                }
                let dispatch = self
                    .dispatch
                    .ok_or_else(|| StoreError::Invalid("当前运行环境无法投递跨对话消息".into()))?;
                if content.trim().is_empty() {
                    return Err(StoreError::Invalid("消息不能为空".into()));
                }
                let content = self.store.redact(content.trim()).await;
                let message = self
                    .store
                    .submit_conversation_message(self.current, *task_id, *recipient, content)
                    .await?;
                dispatch(*task_id);
                Ok(json!({
                    "task_id": task_id,
                    "message_id": message.id,
                    "seq": message.seq,
                    "recipients": message.recipients,
                    "status": "queued",
                }))
            }
        }
    }
}

// Conversation tools may read public history across workspaces. Directed tool
// output and replies to a private source belong to the original exchange.
const PUBLIC_TRANSCRIPT: &str = "coalesce(json_extract(m.body, '$.private'), 0)=0
    AND (json_extract(m.body, '$.kind')!='tool' OR json_array_length(m.body, '$.recipients')=0)
    AND NOT EXISTS (SELECT 1 FROM chat_messages parent
        WHERE parent.task_id=m.task_id AND parent.id=json_extract(m.body, '$.reply_to')
          AND (json_extract(parent.body, '$.private')=1
            OR (json_extract(parent.body, '$.kind')='tool' AND json_array_length(parent.body, '$.recipients')>0)))";

impl Store {
    pub(crate) async fn search_conversations(
        &self,
        current: TaskId,
        query: &str,
        offset: u32,
    ) -> Result<Value> {
        let sql = format!(
            "SELECT t.id, t.workspace, t.status, t.updated_at, substr(g.text, 1, 500) AS title
             FROM tasks t JOIN goals g ON g.id=t.goal_id
             WHERE t.id!=?1 AND (
                 ?2='' OR instr(lower(g.text), lower(?2))>0 OR instr(lower(t.workspace), lower(?2))>0
                 OR EXISTS (SELECT 1 FROM chat_messages m WHERE m.task_id=t.id
                            AND instr(lower(json_extract(m.body, '$.content')), lower(?2))>0
                            AND {PUBLIC_TRANSCRIPT})
             )
             ORDER BY t.updated_at DESC, t.id DESC LIMIT ?3 OFFSET ?4"
        );
        let rows = sqlx::query(&sql)
            .bind(current.to_string())
            .bind(query.trim())
            .bind((PAGE_SIZE + 1) as i64)
            .bind(i64::from(offset))
            .fetch_all(&self.pool)
            .await?;
        let next_offset = (rows.len() > PAGE_SIZE).then(|| offset.saturating_add(PAGE_SIZE as u32));
        let mut conversations = Vec::new();
        for row in rows.iter().take(PAGE_SIZE) {
            conversations.push(json!({
                "task_id": row.get::<&str, _>("id"),
                "title": self.redact(row.get("title")).await,
                "workspace": row.get::<&str, _>("workspace"),
                "status": row.get::<&str, _>("status"),
                "updated_at": row.get::<&str, _>("updated_at"),
            }));
        }
        Ok(json!({"conversations": conversations, "next_offset": next_offset}))
    }

    pub(crate) async fn read_conversation(
        &self,
        task: TaskId,
        cursor: ConversationCursor,
        include_activity: bool,
    ) -> Result<Value> {
        let (state, _) = self.get_task(task).await?;
        let members: Vec<_> = self.agents(task).await?.into_iter().map(|node| {
            json!({"id": node.id, "title": node.title, "role": node.role, "status": node.status})
        }).collect();
        let sql = format!(
            "SELECT 0, json_object('seq', 0, 'kind', 'original_request', 'content', g.text)
             FROM goals g WHERE g.id=?1 AND ?2<=0
             UNION ALL
             SELECT m.seq, json_set(m.body, '$.deliveries', (
                 SELECT json_group_array(json_object('role', json(d.role), 'status', d.status, 'error', d.error))
                 FROM chat_deliveries d WHERE d.message_id=m.id
             ))
             FROM chat_messages m WHERE m.task_id=?3 AND m.seq>=?2
                 AND (?5 OR json_extract(m.body, '$.kind')!='tool')
                 AND {PUBLIC_TRANSCRIPT}
             ORDER BY 1 LIMIT ?4"
        );
        let rows: Vec<(i64, String)> = sqlx::query_as(&sql)
            .bind(state.goal_id.0.to_string())
            .bind(cursor.seq)
            .bind(task.to_string())
            .bind((PAGE_SIZE + 1) as i64)
            .bind(include_activity)
            .fetch_all(&self.pool)
            .await?;
        let mut messages = Vec::new();
        let mut next = None;
        let mut remaining = PAGE_BYTES;
        for (seq, body) in rows {
            if messages.len() == PAGE_SIZE || remaining == 0 {
                next = Some(ConversationCursor { seq, offset: 0 });
                break;
            }
            let mut message: Value = serde_json::from_str(&body)?;
            let text = self
                .redact(message["content"].as_str().unwrap_or_default())
                .await;
            let offset = if seq == cursor.seq { cursor.offset } else { 0 };
            let content = text
                .get(offset..)
                .ok_or_else(|| StoreError::Invalid("无效的对话分页位置".into()))?;
            let excerpt = crate::executor::truncate(content, remaining);
            if excerpt.is_empty() && !content.is_empty() {
                next = Some(ConversationCursor { seq, offset });
                break;
            }
            let end = offset + excerpt.len();
            remaining -= excerpt.len();
            message["content"] = json!(excerpt);
            messages.push(message);
            if end < text.len() {
                next = Some(ConversationCursor { seq, offset: end });
                break;
            }
        }
        Ok(
            json!({"task_id": task, "status": state.status, "members": members, "messages": messages, "next": next}),
        )
    }
}

#[cfg(test)]
mod tests {
    use polaris_core::{ChatKind, Goal, GoalId, TaskState, TaskStatus};

    use super::*;

    #[tokio::test]
    async fn searches_other_workspaces_and_pages_full_activity() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let current = TaskId::new();
        let target = TaskId::new();
        for (id, title, workspace) in [
            (current, "Unique marker in current", "/one"),
            (target, "Earlier conversation", "/two"),
        ] {
            let goal = Goal {
                id: GoalId::new(),
                text: title.into(),
            };
            store.put_goal(&goal).await.unwrap();
            store
                .put_task(
                    &TaskState {
                        id,
                        goal_id: goal.id,
                        status: TaskStatus::Succeeded,
                    },
                    workspace,
                )
                .await
                .unwrap();
        }
        let content = format!("Unique marker {}", "测试".repeat(PAGE_BYTES));
        store
            .role_message(
                target,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                content.clone(),
                None,
            )
            .await
            .unwrap();
        let directed = store
            .role_message(
                target,
                AgentId::new(),
                vec![AgentId::new()],
                ChatKind::Tool,
                "Directed sentinel".into(),
                None,
            )
            .await
            .unwrap();
        store
            .role_message(
                target,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                "Directed reply sentinel".into(),
                Some(directed.id),
            )
            .await
            .unwrap();
        let hidden = store
            .search_conversations(current, "Directed", 0)
            .await
            .unwrap();
        assert!(hidden["conversations"].as_array().unwrap().is_empty());
        let found = store
            .search_conversations(current, "Unique marker", 0)
            .await
            .unwrap();
        let rows = found["conversations"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["task_id"], target.to_string());
        assert_eq!(rows[0]["workspace"], "/two");

        let page = store
            .read_conversation(target, ConversationCursor::default(), false)
            .await
            .unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), 1);
        let mut cursor = ConversationCursor::default();
        let mut reassembled = String::new();
        loop {
            let page = store.read_conversation(target, cursor, true).await.unwrap();
            for item in page["messages"].as_array().unwrap() {
                if item["kind"] == "tool" {
                    reassembled.push_str(item["content"].as_str().unwrap());
                }
            }
            let Some(next) = page["next"].as_object() else {
                break;
            };
            cursor = serde_json::from_value(Value::Object(next.clone())).unwrap();
        }
        assert_eq!(reassembled, content);
    }
}
