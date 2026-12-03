//! Admission and activity tracking for graceful server replacement.

use std::{
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    time::{Duration, Instant},
};

use tokio::{
    sync::{watch, Mutex, MutexGuard},
    task::JoinHandle,
    time::{interval_at, MissedTickBehavior},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Phase {
    Open,
    Draining,
    Closing,
}

/// Whether the old service reached a safe replacement boundary.
#[derive(Debug, PartialEq, Eq)]
pub struct DrainOutcome {
    pub work_drained: bool,
    pub memory_joined: bool,
}
impl DrainOutcome {
    pub fn ready(&self) -> bool {
        self.work_drained && self.memory_joined
    }
}

pub struct Maintenance {
    phase: Mutex<Phase>,
    active: Arc<watch::Sender<usize>>,
    closing: watch::Sender<bool>,
    updating: Arc<AtomicBool>,
}

impl Default for Maintenance {
    fn default() -> Self {
        Self {
            phase: Mutex::new(Phase::Open),
            active: Arc::new(watch::channel(0).0),
            closing: watch::channel(false).0,
            updating: Arc::default(),
        }
    }
}

impl Maintenance {
    pub async fn admission(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().await
    }

    pub(crate) fn update_signal(&self) -> Arc<AtomicBool> {
        self.updating.clone()
    }

    pub fn set_draining(&self, guard: &mut MutexGuard<'_, Phase>, draining: bool) {
        self.updating.store(draining, Ordering::SeqCst);
        **guard = if draining { Phase::Draining } else { Phase::Open };
    }

    /// Register work while holding the admission guard in `Open`.
    /// Keep the token until all of the work's writes have completed.
    pub fn activity(&self) -> Activity {
        self.active.send_modify(|active| *active += 1);
        Activity(self.active.clone())
    }

    /// Wait for admitted work to finish. The gate must already be draining.
    pub async fn idle(&self) {
        let mut active = self.active.subscribe();
        let _ = active.wait_for(|count| *count == 0).await;
    }

    /// Drain the two independent prerequisites. Only the runtime knows when
    /// its current maintenance iteration (including a spawned dream) is safe
    /// to leave, so this waits for the cooperative stop, not a task abort.
    pub async fn wait_for_update(
        &self,
        memory_job: &mut JoinHandle<()>,
        admitted_at: Instant,
        memory_stop_at: Instant,
        max_wait: Duration,
    ) -> DrainOutcome {
        let mut idle = std::pin::pin!(self.idle());
        let period = Duration::from_secs(5);
        let mut progress = interval_at(tokio::time::Instant::now() + period, period);
        progress.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let deadline = tokio::time::sleep(max_wait.saturating_sub(admitted_at.elapsed()));
        tokio::pin!(deadline);
        let mut waiting_for_work = true;
        let mut waiting_for_memory = true;
        tracing::info!(
            active = *self.active.borrow(),
            "waiting for admitted work and memory maintenance to drain"
        );
        while waiting_for_work || waiting_for_memory {
            tokio::select! {
                _ = &mut idle, if waiting_for_work => {
                    waiting_for_work = false;
                    tracing::info!(
                        wait_ms = admitted_at.elapsed().as_millis() as u64,
                        "admitted work drained"
                    );
                }
                result = &mut *memory_job, if waiting_for_memory => {
                    waiting_for_memory = false;
                    let wait_ms = memory_stop_at.elapsed().as_millis() as u64;
                    match result {
                        Ok(()) => tracing::info!(wait_ms, "memory maintenance stopped"),
                        Err(error) => tracing::warn!(%error, wait_ms, "memory maintenance task ended unexpectedly"),
                    }
                }
                _ = &mut deadline => {
                    tracing::warn!(active = *self.active.borrow(), waiting_for_work, waiting_for_memory,
                        "update drain deadline reached; keeping the old service");
                    break;
                }
                _ = progress.tick() => {
                    tracing::info!(
                        active = *self.active.borrow(),
                        admitted_wait_ms = waiting_for_work.then(|| admitted_at.elapsed().as_millis() as u64),
                        memory_wait_ms = waiting_for_memory.then(|| memory_stop_at.elapsed().as_millis() as u64),
                        "still draining for server update"
                    );
                }
            }
        }
        DrainOutcome { work_drained: !waiting_for_work, memory_joined: !waiting_for_memory }
    }

    pub fn closing(&self) -> watch::Receiver<bool> {
        self.closing.subscribe()
    }

    /// Seal admission and notify sockets after a replacement has spawned.
    pub fn seal(&self, mut guard: MutexGuard<'_, Phase>) {
        debug_assert_eq!(*guard, Phase::Draining);
        *guard = Phase::Closing;
        self.closing.send_replace(true);
    }
}

#[must_use = "keep the token alive until the admitted work is finished"]
pub struct Activity(Arc<watch::Sender<usize>>);

impl Drop for Activity {
    fn drop(&mut self) {
        self.0.send_modify(|active| *active -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::Future, task::Poll};

    async fn assert_pending<F: Future>(mut future: std::pin::Pin<&mut F>) {
        std::future::poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
    }

    #[tokio::test]
    async fn update_waits_for_whichever_prerequisite_finishes_last() {
        for memory_first in [false, true] {
            let gate = Maintenance::default();
            let mut admission = gate.admission().await;
            let activity = gate.activity();
            *admission = Phase::Draining;
            drop(admission);

            let (release_memory, held_memory) = tokio::sync::oneshot::channel();
            let mut memory = tokio::spawn(async move { held_memory.await.unwrap() });
            let memory_done = memory.abort_handle();
            let now = Instant::now();
            let mut update = std::pin::pin!(gate.wait_for_update(&mut memory, now, now, Duration::from_secs(30)));
            assert_pending(update.as_mut()).await;

            if memory_first {
                release_memory.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(2), async {
                    while !memory_done.is_finished() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                assert_pending(update.as_mut()).await;
                drop(activity);
            } else {
                drop(activity);
                assert_pending(update.as_mut()).await;
                release_memory.send(()).unwrap();
            }

            assert!(tokio::time::timeout(Duration::from_secs(2), update)
                .await
                .unwrap().ready());
            assert_eq!(*gate.admission().await, Phase::Draining);
            assert!(!*gate.closing().borrow());
        }
    }

    #[tokio::test]
    async fn drain_deadline_preserves_running_work_and_unjoined_memory() {
        for memory_first in [false, true] {
            let gate = Maintenance::default();
            let mut admission = gate.admission().await;
            let activity = gate.activity();
            gate.set_draining(&mut admission, true);
            drop(admission);
            let (release, held) = tokio::sync::oneshot::channel();
            let mut memory = tokio::spawn(async move { held.await.unwrap() });
            let mut release = Some(release);
            let mut activity = Some(activity);
            if memory_first {
                release.take().unwrap().send(()).unwrap();
                while !memory.is_finished() { tokio::task::yield_now().await; }
            } else {
                drop(activity.take());
            }
            let now = Instant::now();
            let result = gate.wait_for_update(&mut memory, now, now, Duration::from_millis(30)).await;
            assert!(!result.ready());
            assert_eq!(result.memory_joined, memory_first);
            assert_eq!(result.work_drained, !memory_first);
            assert!(!*gate.closing().borrow());
            let mut admission = gate.admission().await;
            gate.set_draining(&mut admission, false);
            assert_eq!(*admission, Phase::Open);
            assert!(!gate.update_signal().load(Ordering::SeqCst));
            drop(admission);
            if let Some(release) = release {
                release.send(()).unwrap();
                memory.await.unwrap();
            }
            drop(activity);
            gate.idle().await;
        }
    }

    #[tokio::test]
    async fn waits_for_all_admitted_work_before_cutover() {
        let gate = Maintenance::default();
        let guard = gate.admission().await;
        assert_eq!(*guard, Phase::Open);
        let first = gate.activity();
        let second = gate.activity();
        drop(guard);
        let mut closing = gate.closing();
        *gate.admission().await = Phase::Draining;

        let mut idle = std::pin::pin!(gate.idle());
        std::future::poll_fn(|cx| {
            assert!(idle.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        tokio::spawn(async move { drop(first) }).await.unwrap();
        std::future::poll_fn(|cx| {
            assert!(idle.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert!(!*closing.borrow());
        drop(second);
        idle.await;

        gate.seal(gate.admission().await);
        assert_eq!(*gate.admission().await, Phase::Closing);
        closing.changed().await.unwrap();
        assert!(*closing.borrow());
        assert!(*gate.closing().borrow());
    }
}
