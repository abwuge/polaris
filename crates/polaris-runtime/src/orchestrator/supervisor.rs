//! Task-scoped Actor tree supervisor, cascade cancellation, quiet monitoring, and graceful drain.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use polaris_core::{AgentId, AgentRole, AgentStatus, TaskId};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::store::Store;
use crate::workspace::child_worktree::{ChildWorktreeMeta, MergeReport};

use super::mailbox::ActorEvent;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ChildStatusSnapshot {
    pub agent_id: AgentId,
    pub title: String,
    pub role: AgentRole,
    pub status: AgentStatus,
    pub auto_merge: bool,
    pub quiet_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_report: Option<MergeReport>,
    pub workspace_retained: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

#[derive(Clone)]
pub(crate) struct RegisteredActor {
    pub id: AgentId,
    pub parent_id: Option<AgentId>,
    pub title: String,
    pub role: AgentRole,
    pub stop: CancellationToken,
    pub status: AgentStatus,
    pub worktree: Option<ChildWorktreeMeta>,
    pub auto_merge: bool,
    pub last_merge_report: Option<MergeReport>,
    pub result_summary: String,
    pub completed_revision: u64,
    pub last_activity: tokio::time::Instant,
    pub quiet_reported: bool,
}

#[derive(Default)]
pub(crate) struct ActorRegistry {
    actors: Mutex<HashMap<AgentId, RegisteredActor>>,
    active_children: Arc<Mutex<std::collections::HashSet<AgentId>>>,
}

pub(crate) struct ActorRegistration {
    pub id: AgentId,
    pub parent_id: Option<AgentId>,
    pub title: String,
    pub role: AgentRole,
    pub worktree: Option<ChildWorktreeMeta>,
    pub auto_merge: bool,
}

impl ActorRegistry {
    pub(crate) fn active_children_set(&self) -> Arc<Mutex<std::collections::HashSet<AgentId>>> {
        Arc::clone(&self.active_children)
    }

    pub(crate) fn register(
        &self,
        reg: ActorRegistration,
        root_cancel: &CancellationToken,
    ) -> CancellationToken {
        let mut guard = self.actors.lock().unwrap();
        let stop = reg
            .parent_id
            .and_then(|parent| guard.get(&parent))
            .map_or_else(|| root_cancel.child_token(), |parent| parent.stop.child_token());
        if reg.parent_id.is_some() {
            self.active_children.lock().unwrap().insert(reg.id);
        }
        guard.insert(
            reg.id,
            RegisteredActor {
                id: reg.id,
                parent_id: reg.parent_id,
                title: reg.title,
                role: reg.role,
                stop: stop.clone(),
                status: AgentStatus::Running,
                worktree: reg.worktree,
                auto_merge: reg.auto_merge,
                last_merge_report: None,
                result_summary: String::new(),
                completed_revision: 0,
                last_activity: tokio::time::Instant::now(),
                quiet_reported: false,
            },
        );
        stop
    }

    pub(crate) fn set_completed_revision(&self, id: AgentId, revision: u64) {
        if let Some(actor) = self.actors.lock().unwrap().get_mut(&id) {
            actor.completed_revision = revision;
        }
    }

    pub(crate) fn touch(&self, id: AgentId, status: AgentStatus) {
        if let Some(actor) = self.actors.lock().unwrap().get_mut(&id) {
            actor.status = status;
            actor.last_activity = tokio::time::Instant::now();
            actor.quiet_reported = false;
        }
    }

    pub(crate) fn set_status(&self, id: AgentId, status: AgentStatus) {
        if let Some(actor) = self.actors.lock().unwrap().get_mut(&id) {
            actor.status = status;
            actor.last_activity = tokio::time::Instant::now();
            if status != AgentStatus::Running {
                actor.quiet_reported = false;
            }
        }
    }

    pub(crate) fn mark_terminal(
        &self,
        id: AgentId,
        status: AgentStatus,
        summary: String,
        clear_worktree: bool,
    ) {
        self.active_children.lock().unwrap().remove(&id);
        if let Some(actor) = self.actors.lock().unwrap().get_mut(&id) {
            actor.status = status;
            actor.result_summary = summary;
            actor.last_activity = tokio::time::Instant::now();
            actor.quiet_reported = false;
            if clear_worktree {
                actor.worktree = None;
            }
        }
    }

    pub(crate) fn set_merge_outcome(
        &self,
        child_id: AgentId,
        report: MergeReport,
        clear_worktree: bool,
    ) {
        if let Some(actor) = self.actors.lock().unwrap().get_mut(&child_id) {
            actor.last_merge_report = Some(report);
            if clear_worktree {
                actor.worktree = None;
            }
        }
    }

    pub(crate) fn get(&self, id: AgentId) -> Option<RegisteredActor> {
        self.actors.lock().unwrap().get(&id).cloned()
    }

    pub(crate) fn is_direct_child(&self, parent: AgentId, child: AgentId) -> bool {
        self.actors
            .lock()
            .unwrap()
            .get(&child)
            .is_some_and(|actor| actor.parent_id == Some(parent))
    }

    pub(crate) fn active_direct_children(&self, parent: AgentId) -> Vec<(AgentId, String, AgentStatus)> {
        let mut out: Vec<_> = self
            .actors
            .lock()
            .unwrap()
            .values()
            .filter(|actor| {
                actor.parent_id == Some(parent)
                    && matches!(
                        actor.status,
                        AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
                    )
            })
            .map(|actor| (actor.id, actor.title.clone(), actor.status))
            .collect();
        out.sort_by_key(|(id, _, _)| id.0);
        out
    }

    pub(crate) fn direct_children_snapshots(
        &self,
        parent: AgentId,
        filter: Option<AgentId>,
    ) -> Vec<ChildStatusSnapshot> {
        let now = tokio::time::Instant::now();
        let mut out: Vec<_> = self
            .actors
            .lock()
            .unwrap()
            .values()
            .filter(|actor| {
                actor.parent_id == Some(parent) && filter.is_none_or(|id| actor.id == id)
            })
            .map(|actor| ChildStatusSnapshot {
                agent_id: actor.id,
                title: actor.title.clone(),
                role: actor.role,
                status: actor.status,
                auto_merge: actor.auto_merge,
                quiet_secs: if actor.status == AgentStatus::Running {
                    now.duration_since(actor.last_activity).as_secs()
                } else {
                    0
                },
                merge_report: actor.last_merge_report.clone(),
                workspace_retained: actor.worktree.as_ref().is_some_and(|wt| wt.exists()),
                summary: actor.result_summary.clone(),
            })
            .collect();
        out.sort_by_key(|snap| snap.agent_id.0);
        out
    }

    /// Hard-cancel a non-root actor (cascading to all descendants via child `CancellationToken`).
    /// When `requester` is `Some(parent)`, restricts cancellation to direct children of `parent`.
    pub(crate) fn cancel_agent(&self, target: AgentId, requester: Option<AgentId>) -> bool {
        let guard = self.actors.lock().unwrap();
        let Some(actor) = guard.get(&target) else {
            return false;
        };
        if actor.parent_id.is_none()
            || requester.is_some_and(|parent| actor.parent_id != Some(parent))
            || actor.stop.is_cancelled()
            || matches!(
                actor.status,
                AgentStatus::Succeeded | AgentStatus::Failed | AgentStatus::Cancelled
            )
        {
            return false;
        }
        actor.stop.cancel();
        true
    }

    /// Scan for running non-root actors whose quiet time exceeded `limit`, marking each
    /// once until `touch()` resets `quiet_reported`.
    fn scan_quiet_children(
        &self,
        limit: Duration,
    ) -> (Vec<(AgentId, AgentId, String, u64)>, tokio::time::Instant) {
        let now = tokio::time::Instant::now();
        let mut next = now + limit;
        let mut quiet = Vec::new();
        let mut guard = self.actors.lock().unwrap();
        for actor in guard.values_mut() {
            let Some(parent_id) = actor.parent_id else {
                continue;
            };
            if actor.status != AgentStatus::Running
                || actor.stop.is_cancelled()
                || actor.quiet_reported
            {
                continue;
            }
            let deadline = actor.last_activity + limit;
            if deadline > now {
                next = next.min(deadline);
            } else {
                actor.quiet_reported = true;
                quiet.push((
                    parent_id,
                    actor.id,
                    actor.title.clone(),
                    now.duration_since(actor.last_activity).as_secs(),
                ));
            }
        }
        quiet.sort_by_key(|(_, id, _, _)| id.0);
        (quiet, next)
    }

    pub(crate) fn active_actor_ids(&self) -> Vec<AgentId> {
        self.actors
            .lock()
            .unwrap()
            .values()
            .filter(|a| {
                matches!(
                    a.status,
                    AgentStatus::Pending | AgentStatus::Running | AgentStatus::Idle
                )
            })
            .map(|a| a.id)
            .collect()
    }
}

/// Public task control handle used by `polaris-server` (`RuntimePool`, WebSocket commands)
/// and internal coordinators to cancel tasks, hard-stop individual child agents, or wake
/// actor mailboxes without polling.
#[derive(Clone)]
pub struct TaskControlHandle {
    task_id: Arc<Mutex<Option<TaskId>>>,
    store: Arc<Store>,
    cancel: CancellationToken,
    registry: Arc<ActorRegistry>,
}

impl TaskControlHandle {
    pub(crate) fn new(
        store: Arc<Store>,
        cancel: CancellationToken,
        registry: Arc<ActorRegistry>,
    ) -> Self {
        Self {
            task_id: Arc::new(Mutex::new(None)),
            store,
            cancel,
            registry,
        }
    }

    pub(crate) fn bind_task(&self, task_id: TaskId) {
        *self.task_id.lock().unwrap() = Some(task_id);
    }

    pub fn cancel_task(&self) {
        self.cancel.cancel();
        if let Some(task_id) = *self.task_id.lock().unwrap() {
            self.store.notify_task_mailboxes(task_id);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Hard-cancel a specific non-root child agent (cascading to all its descendants).
    pub fn cancel_agent(&self, agent_id: AgentId) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let cancelled = self.registry.cancel_agent(agent_id, None);
        if cancelled {
            if let Some(task_id) = *self.task_id.lock().unwrap() {
                self.store.notify_actor_mailbox(task_id, agent_id);
            }
        }
        cancelled
    }

    /// Wake a specific actor's mailbox (or all active mailboxes in the task if `None`).
    pub fn wake_mailbox(&self, agent_id: Option<AgentId>) {
        let Some(task_id) = *self.task_id.lock().unwrap() else {
            return;
        };
        match agent_id {
            Some(id) => self.store.notify_actor_mailbox(task_id, id),
            None => self.store.notify_task_mailboxes(task_id),
        }
    }
}

/// Manages the lifecycle of a dynamic `AgentActor` tree for one task invocation.
pub(crate) struct TaskSupervisor {
    task_id: TaskId,
    store: Arc<Store>,
    root_cancel: CancellationToken,
    updating: watch::Receiver<bool>,
    registry: Arc<ActorRegistry>,
    children: Mutex<Vec<JoinHandle<()>>>,
    monitor: Mutex<Option<JoinHandle<()>>>,
    monitor_stop: CancellationToken,
}

impl TaskSupervisor {
    pub(crate) fn new(
        task_id: TaskId,
        store: Arc<Store>,
        root_cancel: CancellationToken,
        updating: watch::Receiver<bool>,
        registry: Arc<ActorRegistry>,
    ) -> Arc<Self> {
        Arc::new(Self {
            task_id,
            store,
            root_cancel,
            updating,
            registry,
            children: Mutex::new(Vec::new()),
            monitor: Mutex::new(None),
            monitor_stop: CancellationToken::new(),
        })
    }

    pub(crate) fn registry(&self) -> &Arc<ActorRegistry> {
        &self.registry
    }

    pub(crate) fn root_cancel(&self) -> &CancellationToken {
        &self.root_cancel
    }

    pub(crate) fn updating(&self) -> watch::Receiver<bool> {
        self.updating.clone()
    }

    pub(crate) fn start_quiet_monitor(self: &Arc<Self>, quiet_limit: Duration) {
        if quiet_limit.is_zero() {
            return;
        }
        let supervisor = Arc::clone(self);
        let stop = self.monitor_stop.clone();
        let root_cancel = self.root_cancel.clone();
        let mut updating = self.updating.clone();
        let handle = tokio::spawn(async move {
            loop {
                let (quiet_list, next_deadline) =
                    supervisor.registry.scan_quiet_children(quiet_limit);
                for (parent_id, child_id, title, quiet_secs) in quiet_list {
                    let _ = supervisor
                        .store
                        .enqueue_actor_event(
                            supervisor.task_id,
                            parent_id,
                            &ActorEvent::ChildQuiet {
                                child_id,
                                title,
                                quiet_secs,
                            },
                        )
                        .await;
                }
                let wake_at = next_deadline
                    .min(tokio::time::Instant::now() + Duration::from_secs(1).min(quiet_limit));
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = root_cancel.cancelled() => break,
                    _ = wait_updating(&mut updating) => break,
                    _ = tokio::time::sleep_until(wake_at) => {}
                }
            }
        });
        *self.monitor.lock().unwrap() = Some(handle);
    }

    pub(crate) fn spawn_child<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(fut);
        let mut guard = self.children.lock().unwrap();
        guard.retain(|h| !h.is_finished());
        guard.push(handle);
    }

    /// Wait for all spawned child actors to finish cleanly.
    ///
    /// - If `drain_for_update` is `true`, actors observe `*updating == true` (P0 `DrainForUpdate`)
    ///   and exit gracefully while keeping their persisted `actor_runtime_state` and child
    ///   worktrees intact for automatic resume after server restart.
    /// - If `drain_for_update` is `false`, any still-active child actors are hard-cancelled
    ///   and awaited before returning.
    pub(crate) async fn shutdown(&self, drain_for_update: bool) {
        self.monitor_stop.cancel();
        let monitor = self.monitor.lock().unwrap().take();
        if let Some(handle) = monitor {
            let _ = handle.await;
        }
        if drain_for_update {
            self.store.notify_task_mailboxes(self.task_id);
        } else {
            for id in self.registry.active_actor_ids() {
                let _ = self.registry.cancel_agent(id, None);
            }
            self.store.notify_task_mailboxes(self.task_id);
        }
        loop {
            let handles: Vec<JoinHandle<()>> = {
                let mut guard = self.children.lock().unwrap();
                std::mem::take(&mut *guard)
            };
            if handles.is_empty() {
                break;
            }
            for handle in handles {
                let _ = handle.await;
            }
        }
    }
}

async fn wait_updating(updating: &mut watch::Receiver<bool>) {
    loop {
        if *updating.borrow() {
            return;
        }
        if updating.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
