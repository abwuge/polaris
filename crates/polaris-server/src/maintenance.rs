//! Admission and activity tracking for graceful server replacement.

use std::sync::Arc;

use tokio::sync::{watch, Mutex, MutexGuard};

#[derive(Debug, PartialEq, Eq)]
pub enum Phase {
    Open,
    Draining,
    Closing,
}

pub struct Maintenance {
    phase: Mutex<Phase>,
    active: Arc<watch::Sender<usize>>,
    closing: watch::Sender<bool>,
}

impl Default for Maintenance {
    fn default() -> Self {
        Self {
            phase: Mutex::new(Phase::Open),
            active: Arc::new(watch::channel(0).0),
            closing: watch::channel(false).0,
        }
    }
}

impl Maintenance {
    pub async fn admission(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().await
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
