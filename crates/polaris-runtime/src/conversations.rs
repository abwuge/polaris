use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;

use crate::store::{Result, StoreError};
use crate::Store;

#[path = "activity.rs"]
mod activity;
#[path = "ancestor_sources.rs"]
mod ancestor_sources;
pub use ancestor_sources::BranchCursor;
#[path = "publications.rs"]
mod publications;

use futures_util::TryStreamExt;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ConversationCursor {
    pub(crate) seq: i64,
    pub(crate) offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) max_bytes: Option<usize>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationView {
    #[default]
    Transcript,
    Publications,
    Observation,
}

impl ConversationView {
    fn is_transcript(&self) -> bool { *self == Self::Transcript }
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
        #[serde(default, skip_serializing_if = "ConversationView::is_transcript")]
        view: ConversationView,
    },
    AncestorSources { #[serde(default)] after: Option<BranchCursor> },
    TracePublication {
        task_id: TaskId,
        report_id: uuid::Uuid,
        #[serde(default)]
        cursor: ConversationCursor,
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
    pub agent: AgentId,
    pub dispatch: Option<&'a ChatDispatch>,
}

impl ConversationAccess<'_> {
    #[cfg(test)]
    pub async fn execute(&self, action: &ConversationAction) -> Result<Value> {
        self.execute_with_room(action, usize::MAX).await
    }

    pub async fn execute_with_room(
        &self,
        action: &ConversationAction,
        room: usize,
    ) -> Result<Value> {
        match action {
            ConversationAction::Search { query, offset } => {
                self.store
                    .search_conversations(self.current, query, *offset, room)
                    .await
            }
            ConversationAction::AncestorSources { after } => self.store.ancestor_sources(self.current,self.agent,after.as_ref(),room,false).await,
            ConversationAction::TracePublication { task_id, report_id, cursor } => {
                self.store.read_project_history(self.current, *task_id, *cursor, room, publications::HistorySource::Investigation(*report_id)).await
            }
            ConversationAction::FindActivity { query, offset } => {
                self.store
                    .find_project_activity(self.current, query, *offset, room)
                    .await
            }
            ConversationAction::Read {
                task_id,
                cursor,
                include_activity,
                view,
            } => {
                if *view == ConversationView::Publications {
                    return self.store.read_project_history(self.current, *task_id, *cursor, room, publications::HistorySource::Publications).await;
                }
                if *view == ConversationView::Observation {
                    return self.store.read_project_history(self.current, *task_id, *cursor, room, publications::HistorySource::Observation(self.agent)).await;
                }
                self.store
                    .read_conversation(
                        *task_id,
                        *cursor,
                        *include_activity,
                        room,
                        (*task_id == self.current).then_some(self.agent),
                    )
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
        room: usize,
    ) -> Result<Value> {
        let sql = format!(
            "SELECT t.id, t.workspace, t.status, t.updated_at, g.text AS title
             FROM tasks t JOIN goals g ON g.id=t.goal_id
             WHERE t.id!=?1 AND (
                 ?2='' OR instr(lower(g.text), lower(?2))>0 OR instr(lower(t.workspace), lower(?2))>0
                 OR EXISTS (SELECT 1 FROM chat_messages m WHERE m.task_id=t.id
                            AND instr(lower(json_extract(m.body, '$.content')), lower(?2))>0
                            AND {PUBLIC_TRANSCRIPT})
             )
             ORDER BY t.updated_at DESC, t.id DESC LIMIT -1 OFFSET ?3"
        );
        let mut rows = sqlx::query(&sql)
            .bind(current.to_string())
            .bind(query.trim())
            .bind(i64::from(offset))
            .fetch(&self.pool);
        let mut next_offset = None;
        let mut remaining = room;
        let mut conversations = Vec::new();
        while let Some(row) = rows.try_next().await? {
            let title = self.redact(row.get("title")).await;
            let item = json!({
                "task_id":row.get::<&str,_>("id"),"title":title.lines().next().unwrap_or_default(),
                "workspace":row.get::<&str,_>("workspace"),"status":row.get::<&str,_>("status"),"updated_at":row.get::<&str,_>("updated_at")
            });
            if item.to_string().len() > remaining && !conversations.is_empty() {
                next_offset = Some(u64::from(offset) + conversations.len() as u64);
                break;
            }
            if item.to_string().len() > remaining {
                return Err(StoreError::Invalid(
                    "上下文不足以容纳一个会话搜索结果，请缩小查询".into(),
                ));
            }
            remaining = remaining.saturating_sub(item.to_string().len());
            conversations.push(item);
        }
        Ok(json!({"conversations": conversations, "next_offset": next_offset}))
    }

    pub(crate) async fn read_conversation(
        &self,
        task: TaskId,
        cursor: ConversationCursor,
        include_activity: bool,
        room: usize,
        owner: Option<AgentId>,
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
                 AND (?4 OR json_extract(m.body, '$.kind')!='tool')
                 AND (({PUBLIC_TRANSCRIPT}) OR (?5 IS NOT NULL AND (
                     json_extract(m.body, '$.sender.role')=?5 OR
                     EXISTS (SELECT 1 FROM json_each(m.body, '$.recipients') r WHERE r.value=?5))))
             ORDER BY 1"
        );
        let mut rows = sqlx::query_as::<_, (i64, String)>(&sql)
            .bind(state.goal_id.0.to_string())
            .bind(cursor.seq)
            .bind(task.to_string())
            .bind(include_activity)
            .bind(owner.map(|role| role.to_string()))
            .fetch(&self.pool);
        let mut messages = Vec::new();
        let mut next = None;
        let mut remaining = room.min(cursor.max_bytes.unwrap_or(usize::MAX));
        while let Some((seq, body)) = rows.try_next().await? {
            if remaining == 0 {
                if messages.is_empty() {
                    return Err(StoreError::Invalid("可用对话分页空间为零".into()));
                }
                next = Some(ConversationCursor {
                    seq,
                    offset: 0,
                    ..cursor
                });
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
                if messages.is_empty() {
                    return Err(StoreError::Invalid(
                        "可用空间不足以容纳下一个 UTF-8 字符".into(),
                    ));
                }
                next = Some(ConversationCursor {
                    seq,
                    offset,
                    ..cursor
                });
                break;
            }
            let end = offset + excerpt.len();
            remaining -= excerpt.len();
            message["content"] = json!(excerpt);
            messages.push(message);
            if end < text.len() {
                next = Some(ConversationCursor {
                    seq,
                    offset: end,
                    ..cursor
                });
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
        let content = format!("Unique marker {}", "测试".repeat(8000));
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
        let recipient = AgentId::new();
        let directed = store
            .role_message(
                target,
                AgentId::new(),
                vec![recipient],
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
        let own = store
            .read_conversation(
                target,
                ConversationCursor::default(),
                true,
                usize::MAX,
                Some(recipient),
            )
            .await
            .unwrap();
        assert!(own["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["content"] == "Directed sentinel"));
        let other = store
            .read_conversation(
                target,
                ConversationCursor::default(),
                true,
                usize::MAX,
                Some(AgentId::new()),
            )
            .await
            .unwrap();
        assert!(!other.to_string().contains("Directed sentinel"));
        let hidden = store
            .search_conversations(current, "Directed", 0, usize::MAX)
            .await
            .unwrap();
        assert!(hidden["conversations"].as_array().unwrap().is_empty());
        let found = store
            .search_conversations(current, "Unique marker", 0, usize::MAX)
            .await
            .unwrap();
        let rows = found["conversations"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["task_id"], target.to_string());
        assert_eq!(rows[0]["workspace"], "/two");

        let page = store
            .read_conversation(
                target,
                ConversationCursor::default(),
                false,
                usize::MAX,
                None,
            )
            .await
            .unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), 1);
        let mut cursor = ConversationCursor::default();
        let mut reassembled = String::new();
        loop {
            let page = store
                .read_conversation(target, cursor, true, 8000, None)
                .await
                .unwrap();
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
