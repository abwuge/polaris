//! Reuse the plugin RPC transport for an encoder with a real memory lifetime.
use std::{path::PathBuf, sync::{Arc, Mutex, Weak}, time::Duration};
use anyhow::{Context, Result};
use polaris_plugin_sdk::{
    embedding::{EmbeddingBatch, EmbeddingRequest},
    plugin_io::{Worker, WorkerPolicy},
};
use serde::{Deserialize, Serialize};
use tokio::{sync::{Mutex as AsyncMutex, watch}, time::Instant};
use crate::embedding::{Assets, LocalConfig};

#[derive(Serialize, Deserialize)]
pub struct Initialize {
    pub dir: PathBuf,
    pub settings: LocalConfig,
}

struct Child {
    worker: Arc<Worker>,
    generation: u64,
    touched: Mutex<Instant>,
}
impl Drop for Child {
    fn drop(&mut self) { self.worker.stop(); }
}
#[derive(Default)]
struct State {
    child: Option<Arc<Child>>,
    next: u64,
}

pub struct EncoderProcess {
    assets: Assets,
    home: PathBuf,
    state: Arc<AsyncMutex<State>>,
    closed: watch::Sender<bool>,
}
impl EncoderProcess {
    pub fn new(home: PathBuf) -> Self {
        Self {
            assets: Assets::new(home.clone()), home,
            state: Arc::new(AsyncMutex::new(State::default())),
            closed: watch::channel(false).0,
        }
    }
    pub fn prepare(&self, settings: &LocalConfig, retry: bool) -> String {
        if retry { self.assets.retry(settings); } else { self.assets.ensure(settings); }
        match self.state.try_lock() {
            Ok(state) if state.child.as_ref().is_some_and(|child| child.worker.is_alive()) =>
                "local: model process running (384 dimensions)".into(),
            Ok(_) => self.assets.status(),
            Err(_) => "local: initializing encoder".into(),
        }
    }
    pub async fn deactivate(&self) {
        self.closed.send_replace(true);
        self.assets.deactivate();
        self.state.lock().await.child.take();
    }
    pub async fn embed(&self, settings: &LocalConfig, request: EmbeddingRequest) -> Result<EmbeddingBatch> {
        let mut closed = self.closed.subscribe();
        anyhow::ensure!(!*closed.borrow(), "embedding configuration changed");
        tokio::select! {
            biased;
            _ = closed.changed() => anyhow::bail!("embedding configuration changed"),
            result = self.embed_active(settings, request) => result,
        }
    }
    async fn embed_active(&self, settings: &LocalConfig, request: EmbeddingRequest) -> Result<EmbeddingBatch> {
        let child = {
            let mut state = self.state.lock().await;
            if !state.child.as_ref().is_some_and(|child| child.worker.is_alive()) {
                state.child.take();
                let dir = self.assets.ready(settings).await.map_err(anyhow::Error::msg)?;
                let executable = std::env::current_exe().context("embedding executable")?;
                let credentials = std::env::var_os("POLARIS_CREDENTIALS_DIR")
                    .map(PathBuf::from).unwrap_or_else(|| self.home.join("credentials"));
                let worker = Worker::start_with_args(
                    &executable, &["--encoder"], &self.home, &credentials, WorkerPolicy::from_host()?,
                )?;
                if let Err(error) = worker.call::<serde_json::Value>("initialize", Initialize {
                    dir, settings: settings.clone(),
                }).await {
                    worker.stop();
                    self.assets.deactivate();
                    return Err(error);
                }
                state.next += 1;
                let generation = state.next;
                state.child = Some(Arc::new(Child {
                    worker, generation, touched: Mutex::new(Instant::now()),
                }));
                if settings.idle_unload_secs > 0 {
                    tokio::spawn(expire_idle(
                        Arc::downgrade(&self.state), generation, Duration::from_secs(settings.idle_unload_secs),
                    ));
                }
            }
            state.child.as_ref().unwrap().clone()
        };
        // Each live RPC owns a child reference. Idle eviction only removes a
        // cache-only child; no waiting writer can block priority queries.
        *child.touched.lock().unwrap() = Instant::now();
        let result = child.worker.call("embed", &request).await;
        *child.touched.lock().unwrap() = Instant::now();
        if result.is_err() {
            let mut state = self.state.lock().await;
            if state.child.as_ref().is_some_and(|cached| Arc::ptr_eq(cached, &child)) {
                state.child.take();
            }
            // Other active requests retain their child and can finish normally.
            // The final owner stops a failed process instead of caching it forever.
        }
        result
    }
}

async fn expire_idle(state: Weak<AsyncMutex<State>>, generation: u64, idle: Duration) {
    let mut delay = idle;
    loop {
        tokio::time::sleep(delay).await;
        let Some(shared) = state.upgrade() else { return };
        delay = idle;
        if let Ok(mut state) = shared.try_lock() {
            let Some(child) = state.child.as_ref().filter(|child| child.generation == generation) else { return };
            if Arc::strong_count(child) == 1 {
                let elapsed = child.touched.lock().unwrap().elapsed();
                if elapsed >= idle {
                    state.child.take();
                    return;
                }
                delay = idle - elapsed;
            }
        };
    }
}
