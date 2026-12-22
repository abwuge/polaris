//! Persistent priority mailbox and actor runtime state for the async Actor kernel.
//!
//! All events targeting an `AgentActor` flow through `actor_mailbox` in SQLite and wake
//! the actor with zero polling via a per-actor `tokio::sync::Notify`. Dequeue and wakeup
//! strictly bias P0 (Cancel / DrainForUpdate / BudgetExhausted) -> P1 (UserMessage /
//! ModelSwitchArmed) -> P2 (delegation, child lifecycle, peer messages, owned tasks).

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use polaris_core::{AgentId, AgentStatus, ChatQuote, ChatSender, TaskId, TaskStatus};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::store::{agent_status_str, Store, StoreError};
use crate::workspace::child_worktree::MergeReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum EventPriority {
    P0 = 0,
    P1 = 1,
    P2 = 2,
}

impl EventPriority {
    pub fn as_i64(self) -> i64 {
        match self {
            Self::P0 => 0,
            Self::P1 => 1,
            Self::P2 => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActorEvent {
    // --- P0: Control / lifecycle interrupts ---
    Cancel,
    DrainForUpdate,
    BudgetExhausted,

    // --- P1: Immediate human / interactive interrupts ---
    UserMessage {
        message_id: Uuid,
        sender: ChatSender,
        content: String,
        #[serde(default)]
        quotes: Vec<ChatQuote>,
        #[serde(default)]
        has_images: bool,
    },
    ModelSwitchArmed,

    // --- P2: Asynchronous orchestration & background completions ---
    ParentDirective {
        from: AgentId,
        content: String,
    },
    PeerMessage {
        from_task: TaskId,
        message_id: Uuid,
        content: String,
    },
    ChildCompleted {
        child_id: AgentId,
        title: String,
        summary: String,
        #[serde(default)]
        merge_report: Option<MergeReport>,
        #[serde(default)]
        workspace_retained: bool,
    },
    ChildFailed {
        child_id: AgentId,
        title: String,
        error: String,
        #[serde(default)]
        workspace_retained: bool,
    },
    ChildCancelled {
        child_id: AgentId,
        title: String,
    },
    ChildMessage {
        child_id: AgentId,
        title: String,
        content: String,
    },
    ChildQuiet {
        child_id: AgentId,
        title: String,
        quiet_secs: u64,
    },
    OwnedTaskSettled {
        owned_task_id: TaskId,
        status: TaskStatus,
        summary: String,
    },
}

impl ActorEvent {
    pub fn priority(&self) -> EventPriority {
        match self {
            Self::Cancel | Self::DrainForUpdate | Self::BudgetExhausted => EventPriority::P0,
            Self::UserMessage { .. } | Self::ModelSwitchArmed => EventPriority::P1,
            Self::ParentDirective { .. }
            | Self::PeerMessage { .. }
            | Self::ChildCompleted { .. }
            | Self::ChildFailed { .. }
            | Self::ChildCancelled { .. }
            | Self::ChildMessage { .. }
            | Self::ChildQuiet { .. }
            | Self::OwnedTaskSettled { .. } => EventPriority::P2,
        }
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::DrainForUpdate => "drain_for_update",
            Self::BudgetExhausted => "budget_exhausted",
            Self::UserMessage { .. } => "user_message",
            Self::ModelSwitchArmed => "model_switch_armed",
            Self::ParentDirective { .. } => "parent_directive",
            Self::PeerMessage { .. } => "peer_message",
            Self::ChildCompleted { .. } => "child_completed",
            Self::ChildFailed { .. } => "child_failed",
            Self::ChildCancelled { .. } => "child_cancelled",
            Self::ChildMessage { .. } => "child_message",
            Self::ChildQuiet { .. } => "child_quiet",
            Self::OwnedTaskSettled { .. } => "owned_task_settled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ActorRuntimeRecord {
    pub task_id: TaskId,
    pub agent_id: AgentId,
    pub parent_id: Option<AgentId>,
    pub workspace_path: PathBuf,
    pub worktree_meta: Option<String>,
    pub status: AgentStatus,
    pub auto_merge: bool,
}

impl Store {
    pub async fn enqueue_actor_event(
        &self,
        task_id: TaskId,
        agent_id: AgentId,
        event: &ActorEvent,
    ) -> crate::store::Result<i64> {
        let now = Utc::now().to_rfc3339();
        let payload = serde_json::to_string(event)?;
        let res = sqlx::query(
            "INSERT INTO actor_mailbox(task_id, agent_id, priority, kind, payload, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(task_id.to_string())
        .bind(agent_id.to_string())
        .bind(event.priority().as_i64())
        .bind(event.kind_str())
        .bind(payload)
        .bind(now)
        .execute(&self.pool)
        .await?;
        let row_id = res.last_insert_rowid();
        self.notify_actor_mailbox(task_id, agent_id);
        Ok(row_id)
    }

    pub async fn drain_actor_mailbox(
        &self,
        task_id: TaskId,
        agent_id: AgentId,
    ) -> crate::store::Result<Vec<ActorEvent>> {
        let task_str = task_id.to_string();
        let agent_str = agent_id.to_string();
        // Fast lock-free read check so an empty mailbox never acquires a SQLite write lock.
        let has_any: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM actor_mailbox
             WHERE task_id = ? AND agent_id = ? AND consumed_at IS NULL
             LIMIT 1",
        )
        .bind(&task_str)
        .bind(&agent_str)
        .fetch_optional(&self.pool)
        .await?;
        if has_any.is_none() {
            return Ok(Vec::new());
        }

        // Single atomic UPDATE ... RETURNING avoids DEFERRED read->write transaction upgrades
        // (SQLITE_BUSY_SNAPSHOT / code 517) under concurrent parent/child Actor writes.
        let now = Utc::now().to_rfc3339();
        let rows = sqlx::query(
            "UPDATE actor_mailbox
             SET consumed_at = ?
             WHERE task_id = ? AND agent_id = ? AND consumed_at IS NULL
             RETURNING priority, id, payload",
        )
        .bind(&now)
        .bind(&task_str)
        .bind(&agent_str)
        .fetch_all(&self.pool)
        .await?;

        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let mut keyed: Vec<(i64, i64, ActorEvent)> = Vec::with_capacity(rows.len());
        for row in rows {
            let priority: i64 = row.try_get("priority")?;
            let id: i64 = row.try_get("id")?;
            let payload: String = row.try_get("payload")?;
            let event: ActorEvent = serde_json::from_str(&payload)?;
            keyed.push((priority, id, event));
        }
        keyed.sort_by_key(|(priority, id, _)| (*priority, *id));
        Ok(keyed.into_iter().map(|(_, _, event)| event).collect())
    }

    pub async fn has_pending_actor_priority(
        &self,
        task_id: TaskId,
        agent_id: AgentId,
        max_priority: EventPriority,
    ) -> crate::store::Result<bool> {
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM actor_mailbox
             WHERE task_id = ? AND agent_id = ? AND consumed_at IS NULL AND priority <= ?
             LIMIT 1",
        )
        .bind(task_id.to_string())
        .bind(agent_id.to_string())
        .bind(max_priority.as_i64())
        .fetch_optional(&self.pool)
        .await?;
        Ok(exists.is_some())
    }

    pub(crate) async fn upsert_actor_runtime_state(
        &self,
        record: &ActorRuntimeRecord,
    ) -> crate::store::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO actor_runtime_state(
                task_id, agent_id, parent_id, workspace_path, worktree_meta, status, auto_merge, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(task_id, agent_id) DO UPDATE SET
                parent_id = excluded.parent_id,
                workspace_path = excluded.workspace_path,
                worktree_meta = excluded.worktree_meta,
                status = excluded.status,
                auto_merge = excluded.auto_merge,
                updated_at = excluded.updated_at",
        )
        .bind(record.task_id.to_string())
        .bind(record.agent_id.to_string())
        .bind(record.parent_id.map(|id| id.to_string()))
        .bind(record.workspace_path.to_string_lossy().to_string())
        .bind(record.worktree_meta.as_deref())
        .bind(agent_status_str(record.status))
        .bind(if record.auto_merge { 1_i64 } else { 0_i64 })
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn actor_runtime_states(
        &self,
        task_id: TaskId,
    ) -> crate::store::Result<Vec<ActorRuntimeRecord>> {
        let rows = sqlx::query(
            "SELECT agent_id, parent_id, workspace_path, worktree_meta, status, auto_merge
             FROM actor_runtime_state
             WHERE task_id = ?
             ORDER BY rowid ASC",
        )
        .bind(task_id.to_string())
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let agent_str: String = row.try_get("agent_id")?;
            let parent_str: Option<String> = row.try_get("parent_id")?;
            let workspace_str: String = row.try_get("workspace_path")?;
            let worktree_meta: Option<String> = row.try_get("worktree_meta")?;
            let status_str: String = row.try_get("status")?;
            let auto_merge: i64 = row.try_get("auto_merge")?;
            let agent_id = AgentId(
                Uuid::parse_str(&agent_str)
                    .map_err(|e| StoreError::Invalid(format!("bad agent_id: {e}")))?,
            );
            let parent_id = match parent_str {
                Some(s) => Some(AgentId(
                    Uuid::parse_str(&s)
                        .map_err(|e| StoreError::Invalid(format!("bad parent_id: {e}")))?,
                )),
                None => None,
            };
            let status = parse_agent_status_lenient(&status_str);
            records.push(ActorRuntimeRecord {
                task_id,
                agent_id,
                parent_id,
                workspace_path: PathBuf::from(workspace_str),
                worktree_meta,
                status,
                auto_merge: auto_merge != 0,
            });
        }
        Ok(records)
    }

    pub(crate) async fn update_actor_runtime_status(
        &self,
        task_id: TaskId,
        agent_id: AgentId,
        status: AgentStatus,
    ) -> crate::store::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE actor_runtime_state SET status = ?, updated_at = ?
             WHERE task_id = ? AND agent_id = ?",
        )
        .bind(agent_status_str(status))
        .bind(now)
        .bind(task_id.to_string())
        .bind(agent_id.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn clear_actor_worktree_meta(
        &self,
        task_id: TaskId,
        agent_id: AgentId,
    ) -> crate::store::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE actor_runtime_state SET worktree_meta = NULL, updated_at = ?
             WHERE task_id = ? AND agent_id = ?",
        )
        .bind(now)
        .bind(task_id.to_string())
        .bind(agent_id.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn parse_agent_status_lenient(raw: &str) -> AgentStatus {
    match raw {
        "pending" => AgentStatus::Pending,
        "running" => AgentStatus::Running,
        "idle" | "waiting" => AgentStatus::Idle,
        "succeeded" => AgentStatus::Succeeded,
        "failed" => AgentStatus::Failed,
        "cancelled" => AgentStatus::Cancelled,
        _ => AgentStatus::Idle,
    }
}

pub(crate) struct ActorMailbox {
    store: Arc<Store>,
    task_id: TaskId,
    agent_id: AgentId,
    cancel: CancellationToken,
    updating: watch::Receiver<bool>,
    notify: Arc<Notify>,
}

impl ActorMailbox {
    pub(crate) fn new(
        store: Arc<Store>,
        task_id: TaskId,
        agent_id: AgentId,
        cancel: CancellationToken,
        updating: watch::Receiver<bool>,
    ) -> Self {
        let notify = store.mailbox_notifier(task_id, agent_id);
        Self {
            store,
            task_id,
            agent_id,
            cancel,
            updating,
            notify,
        }
    }

    pub(crate) async fn drain_ready(&self) -> crate::store::Result<Vec<ActorEvent>> {
        let mut out = Vec::new();
        if self.cancel.is_cancelled() {
            out.push(ActorEvent::Cancel);
        }
        if *self.updating.borrow() {
            out.push(ActorEvent::DrainForUpdate);
        }
        let persisted = self
            .store
            .drain_actor_mailbox(self.task_id, self.agent_id)
            .await?;
        out.extend(persisted);
        Ok(out)
    }

    /// Fast step-boundary check for pending P1 interrupts (user messages / model switches).
    /// P0 signals (`Cancel`, `DrainForUpdate`) are handled explicitly at their own boundaries
    /// so an in-flight update drain never disguises itself as a user-message deferral.
    pub(crate) async fn has_p1(&self) -> bool {
        self.store
            .has_pending_actor_priority(self.task_id, self.agent_id, EventPriority::P1)
            .await
            .unwrap_or(false)
    }

    /// Zero-polling suspension until at least one event arrives, strictly biased P0 -> P1 -> P2.
    pub(crate) async fn wait_event(&mut self) -> crate::store::Result<Vec<ActorEvent>> {
        loop {
            if self.cancel.is_cancelled() {
                return Ok(vec![ActorEvent::Cancel]);
            }
            if *self.updating.borrow() {
                return Ok(vec![ActorEvent::DrainForUpdate]);
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let drained = self
                .store
                .drain_actor_mailbox(self.task_id, self.agent_id)
                .await?;
            if !drained.is_empty() {
                return Ok(drained);
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    return Ok(vec![ActorEvent::Cancel]);
                }
                _ = wait_for_updating(&mut self.updating) => {
                    return Ok(vec![ActorEvent::DrainForUpdate]);
                }
                _ = notified => {}
            }
        }
    }
}

impl Drop for ActorMailbox {
    fn drop(&mut self) {
        self.store
            .remove_mailbox_notifier(self.task_id, self.agent_id, &self.notify);
    }
}

async fn wait_for_updating(updating: &mut watch::Receiver<bool>) {
    loop {
        if *updating.borrow() {
            return;
        }
        if updating.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{Goal, GoalId, TaskState};

    async fn setup_store_and_task() -> (tempfile::TempDir, Arc<Store>, TaskId, AgentId) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("mailbox.db")).await.unwrap());
        let goal = Goal {
            id: GoalId::new(),
            text: "mailbox test".into(),
        };
        store.put_goal(&goal).await.unwrap();
        let task_id = TaskId::new();
        store
            .put_task(
                &TaskState {
                    id: task_id,
                    goal_id: goal.id,
                    status: TaskStatus::Running,
                },
                "/tmp",
            )
            .await
            .unwrap();
        let agent_id = AgentId::new();
        (dir, store, task_id, agent_id)
    }

    #[tokio::test]
    async fn mailbox_dequeues_strictly_p0_then_p1_then_p2_and_wakes_without_polling() {
        let (_dir, store, task_id, agent_id) = setup_store_and_task().await;
        let cancel = CancellationToken::new();
        let (_tx, updating) = watch::channel(false);
        let mut mailbox = ActorMailbox::new(store.clone(), task_id, agent_id, cancel, updating);

        // Enqueue P2 first, then P1, then P0.
        store
            .enqueue_actor_event(
                task_id,
                agent_id,
                &ActorEvent::ChildQuiet {
                    child_id: AgentId::new(),
                    title: "Worker".into(),
                    quiet_secs: 60,
                },
            )
            .await
            .unwrap();
        store
            .enqueue_actor_event(
                task_id,
                agent_id,
                &ActorEvent::UserMessage {
                    message_id: Uuid::new_v4(),
                    sender: ChatSender::User,
                    content: "urgent".into(),
                    quotes: Vec::new(),
                    has_images: false,
                },
            )
            .await
            .unwrap();
        store
            .enqueue_actor_event(task_id, agent_id, &ActorEvent::BudgetExhausted)
            .await
            .unwrap();

        assert!(mailbox.has_p1().await);
        let events = mailbox.wait_event().await.unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].priority(), EventPriority::P0);
        assert_eq!(events[1].priority(), EventPriority::P1);
        assert_eq!(events[2].priority(), EventPriority::P2);
        assert!(!mailbox.has_p1().await);

        // Now verify zero-polling wakeup from Idle when an event arrives later.
        let store_clone = store.clone();
        let waiter = tokio::spawn(async move { mailbox.wait_event().await.unwrap() });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        store_clone
            .enqueue_actor_event(
                task_id,
                agent_id,
                &ActorEvent::ParentDirective {
                    from: AgentId::new(),
                    content: "pivot now".into(),
                },
            )
            .await
            .unwrap();
        let woken = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].kind_str(), "parent_directive");
    }
}
