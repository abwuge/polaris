//! Task cancellation and chat admission. Live state is published by the Store.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use uuid::Uuid;
use crate::maintenance::Maintenance;
use polaris_core::{AutonomousDecisionSummary, TaskId};
use polaris_runtime::CancelHandle;
use tokio::sync::{Mutex, RwLock};

#[derive(Default)]
pub struct RuntimePool {
    tasks: Mutex<HashMap<TaskId, CancelHandle>>,
    chats: Mutex<HashMap<TaskId, Arc<Mutex<()>>>>,
    last_autonomous_decision: RwLock<Option<AutonomousDecisionSummary>>,
    /// Manual triggers and the background timer must serialize admission on this server.
    pub(crate) autonomous_cycle_lock: Mutex<()>,
    card_actions: Mutex<HashMap<Uuid, Weak<Mutex<()>>>>,
    pub maintenance: Arc<Maintenance>,
}

impl RuntimePool {
    pub fn new() -> Self { Self::default() }

    pub async fn set_last_autonomous_decision(&self, summary: AutonomousDecisionSummary) {
        *self.last_autonomous_decision.write().await = Some(summary);
    }

    pub async fn last_autonomous_decision(&self) -> Option<AutonomousDecisionSummary> {
        self.last_autonomous_decision.read().await.clone()
    }

    /// Keep a Git revert and a competing decision on the same card ordered
    /// without blocking unrelated cards or holding a database write lock.
    pub(crate) async fn lock_card(&self, id: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        let mut cards = self.card_actions.lock().await;
        cards.retain(|_, lock| lock.strong_count() > 0);
        let lock = cards.get(&id).and_then(Weak::upgrade).unwrap_or_else(|| {
            let lock = Arc::new(Mutex::new(()));
            cards.insert(id, Arc::downgrade(&lock));
            lock
        });
        drop(cards);
        lock.lock_owned().await
    }

    pub async fn chat_lock(&self, id: TaskId) -> Arc<Mutex<()>> {
        self.chats.lock().await.entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    pub async fn get(&self, task_id: TaskId) -> Option<CancelHandle> {
        self.tasks.lock().await.get(&task_id).cloned()
    }

    pub async fn clear_cancel(&self, task_id: TaskId) {
        self.tasks.lock().await.remove(&task_id);
    }

    pub async fn prune_chat_lock(&self, task_id: TaskId) {
        let mut chats = self.chats.lock().await;
        if chats.get(&task_id).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            chats.remove(&task_id);
        }
    }

    pub async fn remove(&self, task_id: TaskId) {
        self.clear_cancel(task_id).await;
        self.prune_chat_lock(task_id).await;
    }

    pub async fn set_cancel(&self, task_id: TaskId, cancel: CancelHandle) {
        self.tasks.lock().await.insert(task_id, cancel);
    }
}
