//! Per-task orchestrator pool with broadcast channels for live subscribers.
//!
//! The orchestrator itself is unchanged — it writes to the Store as it runs.
//! We tail the store on a tokio task and republish via a per-task broadcast
//! so multiple WebSocket clients can subscribe without re-reading SQLite
//! independently.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::maintenance::Maintenance;

use polaris_core::{EventSeq, TaskId};
use polaris_protocol::{AlertKind, ProgressView, ServerEvent, TaskScopedEvent};
use polaris_runtime::{CancelHandle, ExecutionSessions, Store};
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
    pub maintenance: Arc<Maintenance>,
    pub execution_sessions: Arc<ExecutionSessions>,
}

impl RuntimePool {
    pub fn new() -> Self {
        Self::default()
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
        self.execution_sessions.remove(task_id).await;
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
    mut last_event: EventSeq,
    global_tx: broadcast::Sender<ServerEvent>,
    mut settled: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_chat = None;
        let mut last_decisions = HashMap::new();
        let mut last_progress: Option<ProgressView> = None;
        // One historical read per execution round, then accumulate each
        // streamed event once. Do not rescan large tool transcripts per step.
        let mut recorded_usage = match store.recorded_usage(task_id, last_event).await {
            Ok(usage) => Some(usage),
            Err(error) => { warn!("tailer recorded_usage failed: {error}"); None }
        };

        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let channel = pool.get(task_id).await;
            let Some(channel) = channel else { break };

            // The last poll starts after the orchestrator has saved its final agent state.
            let finished = !matches!(
                settled.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            );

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
                        if let Some(usage) = &mut recorded_usage {
                            usage.observe(&ev.kind);
                        }
                        if matches!(ev.kind, polaris_core::EventKind::TaskTitleChanged { .. }) {
                            let _ = global_tx.send(ServerEvent::TasksChanged);
                        }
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

            // progress and lifetime metering are separate: a fresh round
            // may reset its budget without erasing the historical totals.
            if recorded_usage.is_none() {
                recorded_usage = store.recorded_usage(task_id, last_event).await.ok();
            }
            if let Some(usage) = recorded_usage {
                match store.get_progress(task_id).await {
                    Ok(p) => {
                        let (steps,tokens_used,wall_clock_secs,pct_used) = p.unwrap_or_default();
                        let progress = ProgressView {steps,tokens_used,wall_clock_secs,pct_used,recorded_usage:usage};
                        if last_progress.as_ref() != Some(&progress) {
                            last_progress = Some(progress.clone());
                            channel.send(TaskScopedEvent::Progress(progress));
                        }
                    }
                    Err(e) => warn!("tailer get_progress failed: {e}"),
                }
            }

            if finished {
                match store.get_task(task_id).await {
                    Ok((task, _)) => {
                        channel.send(TaskScopedEvent::Status(task.status));
                        let _ = global_tx.send(ServerEvent::Alert {
                            alert_id: uuid::Uuid::new_v4(),
                            kind: AlertKind::TaskCompleted,
                            payload: json!({
                                "task_id": task_id,
                                "status": task.status,
                            }),
                        });
                    }
                    Err(e) => warn!("tailer get_task failed: {e}"),
                }
                break;
            }
        }
    })
}
