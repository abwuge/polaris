//! Task cancellation and chat admission. Live state is published by the Store.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;
use crate::maintenance::Maintenance;
use polaris_core::{AutonomousDecisionSummary, TaskId};
use polaris_runtime::TaskControlHandle;
use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore};

pub const MAX_UNAUTHED_WS_CONNS: usize = 16;
const PRE_AUTH_BACKOFF_BASE: Duration = Duration::from_millis(50);
const PRE_AUTH_BACKOFF_MAX: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreAuthReject {
    TooManyPending,
    Backoff(Duration),
}

#[derive(Default)]
struct PreAuthBackoff {
    consecutive_failures: u32,
    retry_after: Option<Instant>,
}

pub struct PreAuthGate {
    permits: Arc<Semaphore>,
    backoff: StdMutex<PreAuthBackoff>,
}

impl Default for PreAuthGate {
    fn default() -> Self {
        Self::new(MAX_UNAUTHED_WS_CONNS)
    }
}

impl PreAuthGate {
    pub fn new(max_pending: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(max_pending)),
            backoff: StdMutex::new(PreAuthBackoff::default()),
        }
    }

    pub fn try_acquire(&self) -> Result<OwnedSemaphorePermit, PreAuthReject> {
        {
            let guard = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(until) = guard.retry_after {
                let now = Instant::now();
                if until > now {
                    return Err(PreAuthReject::Backoff(until - now));
                }
            }
        }
        self.permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| PreAuthReject::TooManyPending)
    }

    pub fn record_failure(&self) {
        let mut guard = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
        let shift = guard.consecutive_failures.saturating_sub(1).min(6);
        let delay = PRE_AUTH_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(PRE_AUTH_BACKOFF_MAX);
        guard.retry_after = Some(Instant::now() + delay);
    }

    pub fn record_success(&self) {
        let mut guard = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        guard.consecutive_failures = 0;
        guard.retry_after = None;
    }

    #[cfg(test)]
    pub fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

#[derive(Default)]
pub struct RuntimePool {
    tasks: Mutex<HashMap<TaskId, TaskControlHandle>>,
    chats: Mutex<HashMap<TaskId, Arc<Mutex<()>>>>,
    /// Separate lock for slow git rebase/commit/checkout in worktree_coordinator
    /// so git integration never blocks `handle_followup` / `submit_user_message`.
    worktree_git_locks: Mutex<HashMap<TaskId, Arc<Mutex<()>>>>,
    last_autonomous_decision: RwLock<Option<AutonomousDecisionSummary>>,
    /// Manual triggers and the background timer must serialize admission on this server.
    pub(crate) autonomous_cycle_lock: Mutex<()>,
    card_actions: Mutex<HashMap<Uuid, Weak<Mutex<()>>>>,
    pub maintenance: Arc<Maintenance>,
    pub pre_auth: PreAuthGate,
    login_seq: AtomicU64,
}

impl RuntimePool {
    pub fn new() -> Self { Self::default() }

    pub fn next_login_seq(&self) -> u64 {
        self.login_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn current_login_seq(&self) -> u64 {
        self.login_seq.load(Ordering::Acquire)
    }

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

    pub async fn worktree_git_lock(&self, id: TaskId) -> Arc<Mutex<()>> {
        self.worktree_git_locks.lock().await.entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    pub async fn get(&self, task_id: TaskId) -> Option<TaskControlHandle> {
        self.tasks.lock().await.get(&task_id).cloned()
    }

    pub async fn clear_control(&self, task_id: TaskId) {
        self.tasks.lock().await.remove(&task_id);
    }

    pub async fn prune_chat_lock(&self, task_id: TaskId) {
        let mut chats = self.chats.lock().await;
        if chats.get(&task_id).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            chats.remove(&task_id);
        }
    }

    pub async fn prune_worktree_git_lock(&self, task_id: TaskId) {
        let mut locks = self.worktree_git_locks.lock().await;
        if locks.get(&task_id).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            locks.remove(&task_id);
        }
    }

    pub async fn remove(&self, task_id: TaskId) {
        self.clear_control(task_id).await;
        self.prune_chat_lock(task_id).await;
        self.prune_worktree_git_lock(task_id).await;
    }

    pub async fn set_control(&self, task_id: TaskId, control: TaskControlHandle) {
        self.tasks.lock().await.insert(task_id, control);
    }
}
