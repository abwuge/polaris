//! Per-task orchestrator pool with broadcast channels for live subscribers.
//!
//! The orchestrator itself is unchanged — it writes to the Store as it runs.
//! We tail the store on a tokio task and republish via a per-task broadcast
//! so multiple WebSocket clients can subscribe without re-reading SQLite
//! independently.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use polaris_core::{EventSeq, TaskId, TaskStatus};
use polaris_protocol::{AlertKind, ProgressView, ServerEvent, TaskScopedEvent};
use polaris_runtime::{CancelHandle, Store};
use serde_json::json;
use tokio::sync::{broadcast, Mutex};
use tracing::warn;

/// One channel per task. Subscribers see events appended after they connect;
/// historical replay comes from the Store directly.
pub struct TaskChannel {
    pub tx: broadcast::Sender<TaskScopedEvent>,
    pub cancel: Option<CancelHandle>,
}

impl Default for TaskChannel {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx, cancel: None }
    }
}

impl TaskChannel {
    pub fn subscribe(&self) -> broadcast::Receiver<TaskScopedEvent> {
        self.tx.subscribe()
    }

    pub fn send(&self, ev: TaskScopedEvent) {
        let _ = self.tx.send(ev);
    }
}

#[derive(Default)]
pub struct RuntimePool {
    tasks: Mutex<HashMap<TaskId, Arc<TaskChannel>>>,
    chats: Mutex<HashMap<TaskId, Arc<Mutex<()>>>>,
    workspaces: Mutex<HashMap<std::path::PathBuf, Arc<Mutex<()>>>>,
}

impl RuntimePool {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn workspace_lock(&self, path: std::path::PathBuf) -> Arc<Mutex<()>> {
        self.workspaces
            .lock()
            .await
            .entry(path)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn chat_lock(&self, id: TaskId) -> Arc<Mutex<()>> {
        self.chats
            .lock()
            .await
            .entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn ensure(&self, task_id: TaskId) -> Arc<TaskChannel> {
        let mut g = self.tasks.lock().await;
        g.entry(task_id)
            .or_insert_with(|| Arc::new(TaskChannel::default()))
            .clone()
    }

    pub async fn get(&self, task_id: TaskId) -> Option<Arc<TaskChannel>> {
        self.tasks.lock().await.get(&task_id).cloned()
    }

    pub async fn remove(&self, task_id: TaskId) {
        self.tasks.lock().await.remove(&task_id);
        let mut chats = self.chats.lock().await;
        if chats.get(&task_id).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            chats.remove(&task_id);
        }
    }

    pub async fn set_cancel(&self, task_id: TaskId, cancel: CancelHandle) {
        let mut g = self.tasks.lock().await;
        let channel = g
            .entry(task_id)
            .or_insert_with(|| Arc::new(TaskChannel::default()));
        // The Arc points to a TaskChannel with a Sender we can clone, but we
        // need to write to its `cancel` field — which is behind Arc, so we
        // replace with a fresh TaskChannel that reuses the broadcast sender.
        let new = Arc::new(TaskChannel {
            tx: channel.tx.clone(),
            cancel: Some(cancel),
        });
        *channel = new;
    }
}

/// Spawn a tokio task that tails the Store for new events / decisions /
/// progress and republishes to the per-task channel. This is the simplest
/// way to keep the orchestrator code path untouched.
pub fn spawn_task_tailer(
    store: Arc<Store>,
    pool: Arc<RuntimePool>,
    task_id: TaskId,
    global_tx: broadcast::Sender<ServerEvent>,
) {
    tokio::spawn(async move {
        let mut last_chat = None;
        let mut last_event = EventSeq::ZERO;
        let mut last_decisions = HashMap::new();
        let mut last_progress: Option<(u64, u64, u64, u8)> = None;
        let mut last_status: Option<TaskStatus> = None;

        // Seed event cursor — subscribers receive only future events live;
        // the snapshot replay from Store covers the past.
        if let Ok(seq) = store.last_event_seq(task_id).await {
            last_event = seq;
        }

        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let channel = pool.get(task_id).await;
            let Some(channel) = channel else { break };

            if let Ok(signature) = store.chat_signature(task_id).await {
                if Some(signature) != last_chat {
                    last_chat = Some(signature);
                    let _ = global_tx.send(ServerEvent::ChatChanged { task_id });
                }
            }

            // events
            match store.events_after(task_id, last_event).await {
                Ok(evs) => {
                    for ev in evs {
                        last_event = ev.seq;
                        channel.send(TaskScopedEvent::Event(ev));
                    }
                }
                Err(e) => warn!("tailer events_after failed: {e}"),
            }

            // decisions (full list; cheap; emit deltas)
            match store.list_decisions(task_id).await {
                Ok(dec) => {
                    for decision in dec {
                        let value = serde_json::to_string(&decision).unwrap_or_default();
                        if last_decisions.get(&decision.id) != Some(&value) {
                            last_decisions.insert(decision.id, value);
                            channel.send(TaskScopedEvent::Decision(decision));
                        }
                    }
                }
                Err(e) => warn!("tailer list_decisions failed: {e}"),
            }

            // progress
            match store.get_progress(task_id).await {
                Ok(Some(p)) => {
                    if Some(p) != last_progress {
                        last_progress = Some(p);
                        channel.send(TaskScopedEvent::Progress(ProgressView {
                            steps: p.0,
                            tokens_used: p.1,
                            wall_clock_secs: p.2,
                            pct_used: p.3,
                        }));
                    }
                }
                Ok(None) => {}
                Err(e) => warn!("tailer get_progress failed: {e}"),
            }

            // status
            match store.get_task(task_id).await {
                Ok((task, _)) => {
                    if Some(task.status) != last_status {
                        last_status = Some(task.status);
                        channel.send(TaskScopedEvent::Status(task.status));
                    }
                    if matches!(
                        task.status,
                        TaskStatus::Succeeded
                            | TaskStatus::Failed
                            | TaskStatus::Halted
                            | TaskStatus::Aborted
                    ) {
                        // Final sweep of late events, chat messages, decisions, and progress.
                        if let Ok(signature) = store.chat_signature(task_id).await {
                            if Some(signature) != last_chat {
                                let _ = global_tx.send(ServerEvent::ChatChanged { task_id });
                            }
                        }
                        if let Ok(evs) = store.events_after(task_id, last_event).await {
                            for ev in evs {
                                channel.send(TaskScopedEvent::Event(ev));
                            }
                        }
                        if let Ok(dec) = store.list_decisions(task_id).await {
                            for decision in dec {
                                let value = serde_json::to_string(&decision).unwrap_or_default();
                                if last_decisions.get(&decision.id) != Some(&value) {
                                    channel.send(TaskScopedEvent::Decision(decision));
                                }
                            }
                        }
                        if let Ok(Some(p)) = store.get_progress(task_id).await {
                            if Some(p) != last_progress {
                                channel.send(TaskScopedEvent::Progress(ProgressView {
                                    steps: p.0,
                                    tokens_used: p.1,
                                    wall_clock_secs: p.2,
                                    pct_used: p.3,
                                }));
                            }
                        }
                        let _ = global_tx.send(ServerEvent::Alert {
                            alert_id: uuid::Uuid::new_v4(),
                            kind: AlertKind::TaskCompleted,
                            payload: json!({
                                "task_id": task_id,
                                "status": task.status,
                            }),
                        });
                        pool.remove(task_id).await;
                        break;
                    }
                }
                Err(e) => {
                    warn!("tailer get_task failed: {e}");
                    break;
                }
            }
        }
    });
}
