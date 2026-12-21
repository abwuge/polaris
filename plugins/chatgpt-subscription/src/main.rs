mod chatgpt;
mod chatgpt_client;

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use polaris_core::ProviderProfile;
use polaris_plugin_sdk::{
    llm::{
        models::{AccountLogin, ConnectedAccount, ModelBinding, ModelProvider},
        *,
    },
    plugin_io,
};
use serde_json::json;
use tokio::{
    sync::{oneshot, watch, Mutex},
    task::AbortHandle,
    time::Instant,
};
use uuid::Uuid;

enum LoginEntry {
    Pending {
        attempt: AccountLogin,
        expires_at: Instant,
    },
    Running {
        cancel: Option<oneshot::Sender<()>>,
        abort: AbortHandle,
        done: watch::Receiver<bool>,
    },
}

#[derive(Default)]
struct LoginAttempts {
    entries: HashMap<Uuid, LoginEntry>,
}

impl LoginAttempts {
    fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| match entry {
            LoginEntry::Pending { expires_at, .. } => *expires_at > now,
            LoginEntry::Running { done, .. } => !*done.borrow(),
        });
    }

    fn insert_pending(&mut self, id: Uuid, attempt: AccountLogin, ttl: Duration) {
        self.prune_expired(Instant::now());
        self.entries.insert(
            id,
            LoginEntry::Pending {
                attempt,
                expires_at: Instant::now() + ttl,
            },
        );
    }

    fn start_finish(
        &mut self,
        id: Uuid,
    ) -> Result<tokio::task::JoinHandle<Result<ConnectedAccount>>> {
        self.prune_expired(Instant::now());
        let attempt = match self.entries.remove(&id) {
            Some(LoginEntry::Pending { attempt, .. }) => attempt,
            Some(running @ LoginEntry::Running { .. }) => {
                self.entries.insert(id, running);
                anyhow::bail!("login attempt already finishing");
            }
            None => anyhow::bail!("login attempt not found"),
        };
        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        let (done_tx, done_rx) = watch::channel(false);
        let handle = tokio::spawn(async move {
            let outcome = {
                let finish_fut = attempt.finish;
                tokio::pin!(finish_fut);
                tokio::select! {
                    biased;
                    _ = &mut cancel_rx => Err(anyhow::anyhow!("ChatGPT 登录已取消")),
                    res = &mut finish_fut => res,
                }
                // `finish_fut` (owning LoginAttempt and its OwnedMutexGuard<()>)
                // is dropped at the end of this block BEFORE signalling `done_tx`.
            };
            let _ = done_tx.send(true);
            outcome
        });
        let abort = handle.abort_handle();
        self.entries.insert(
            id,
            LoginEntry::Running {
                cancel: Some(cancel_tx),
                abort,
                done: done_rx,
            },
        );
        Ok(handle)
    }

    fn remove_running(&mut self, id: Uuid) {
        if matches!(self.entries.get(&id), Some(LoginEntry::Running { .. })) {
            self.entries.remove(&id);
        }
    }
}

async fn cancel_login_attempt(attempts: &Mutex<LoginAttempts>, id: Uuid) {
    let entry = {
        let mut guard = attempts.lock().await;
        guard.prune_expired(Instant::now());
        guard.entries.remove(&id)
    };
    match entry {
        Some(LoginEntry::Pending { attempt, .. }) => {
            // Dropping pending attempt immediately releases ChatGptAuth::login lock.
            drop(attempt);
        }
        Some(LoginEntry::Running {
            cancel,
            abort,
            mut done,
        }) => {
            if let Some(tx) = cancel {
                let _ = tx.send(());
            }
            // Wait until the running task drops its LoginAttempt (and OwnedMutexGuard).
            if tokio::time::timeout(Duration::from_secs(2), done.wait_for(|&d| d))
                .await
                .is_err()
            {
                abort.abort();
                while !abort.is_finished() {
                    tokio::task::yield_now().await;
                }
            }
        }
        None => {}
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let home = std::env::var_os("POLARIS_CREDENTIALS_DIR").context("missing POLARIS_CREDENTIALS_DIR")?;
    let policy = plugin_io::WorkerPolicy::from_host()?;
    let provider = Arc::new(chatgpt::ChatGptProvider {
        auth: chatgpt::ChatGptAuth::new(home.into())?,
        transport: polaris_responses::Transport::new(policy.model_connect, policy.model_idle, policy.repetition),
    });
    let attempts = Arc::new(Mutex::new(LoginAttempts::default()));
    let sessions = Arc::new(Mutex::new(HashMap::<Uuid, (String, Arc<dyn LlmClient>)>::new()));
    plugin_io::serve(move |method, data| {
        let provider = provider.clone();
        let attempts = attempts.clone();
        let sessions = sessions.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "chatgpt-subscription"]),
                "configure" => {
                    let config: plugin_io::PluginConfiguration = serde_json::from_value(data)?;
                    provider.auth.configure(&config.settings)?;
                    json!(())
                }
                "ready" => json!(provider.ready(&serde_json::from_value(data)?).await?),
                "account" => json!(
                    provider
                        .account(&serde_json::from_value::<String>(data)?)
                        .await?
                ),
                "models" => json!(provider.models(&serde_json::from_value(data)?).await?),
                "sign_out" | "forget" => {
                    let id: String = serde_json::from_value(data)?;
                    sessions.lock().await.retain(|_, (profile, _)| profile != &id);
                    if method == "sign_out" {
                        json!(provider.sign_out(&id).await?)
                    } else {
                        json!(provider.forget(&id).await?)
                    }
                }
                "begin_login" => {
                    attempts.lock().await.prune_expired(Instant::now());
                    let attempt = provider.begin(serde_json::from_value(data)?).await?;
                    let id = Uuid::new_v4();
                    let url = attempt.url.clone();
                    let ttl = provider.auth.login_timeout();
                    attempts.lock().await.insert_pending(id, attempt, ttl);
                    json!([id, url])
                }
                "finish_login" => {
                    let id = serde_json::from_value::<Uuid>(data)?;
                    let handle = attempts.lock().await.start_finish(id)?;
                    let result = match handle.await {
                        Ok(res) => res,
                        Err(_) => Err(anyhow::anyhow!("ChatGPT 登录已取消")),
                    };
                    attempts.lock().await.remove_running(id);
                    json!(result?)
                }
                "cancel_login" => {
                    let id = serde_json::from_value::<Uuid>(data)?;
                    cancel_login_attempt(&attempts, id).await;
                    json!(null)
                }
                "model_binding" => {
                    let profile: ProviderProfile = serde_json::from_value(data)?;
                    let client = provider.client(&profile).await?;
                    json!(ModelBinding { native_tools: client.supports_native_tools(), single_dispatch: true, identity: client.execution_identity(), sessions: client.execution_session().is_some(), remote_compaction: client.uses_remote_compaction(&ModelId::new(profile.default_model.clone())), image_generation: client.supports_image_generation() })
                }
                "open_session" => {
                    let (id, profile, identity): (Uuid, ProviderProfile, Option<u64>) = serde_json::from_value(data)?;
                    let client = provider.client(&profile).await?;
                    anyhow::ensure!(client.execution_identity() == identity, "model binding changed");
                    let session = client.execution_session().context("model does not support sessions")?;
                    let mut active = sessions.lock().await;
                    anyhow::ensure!(!active.contains_key(&id), "duplicate model session");
                    active.insert(id, (profile.id, session));
                    json!(null)
                }
                "close_session" => {
                    let id: Uuid = serde_json::from_value(data)?;
                    sessions.lock().await.remove(&id);
                    json!(null)
                }
                "generate_image" => {
                    let (profile, request): (ProviderProfile, ImageGenerationRequest) = serde_json::from_value(data)?;
                    let client = provider.client(&profile).await?;
                    json!(client.generate_image(request).await)
                }
                "complete" | "input_bound" | "compact" => {
                    let (profile, session, request): (ProviderProfile, Option<Uuid>, LlmRequest) =
                        serde_json::from_value(data)?;
                    let client = match session {
                        Some(id) => {
                            let active = sessions.lock().await;
                            let (owner, client) = active.get(&id).context("model session is closed")?;
                            anyhow::ensure!(owner == &profile.id, "model session belongs to another account");
                            client.clone()
                        }
                        None => provider.client(&profile).await?,
                    };
                    if method == "input_bound" {
                        json!(Ok::<Option<u64>,LlmError>(client.input_token_bound(&request).await))
                    } else if method == "compact" {
                        json!(client.compact(request).await)
                    } else {
                        json!(client.complete(request).await)
                    }
                }
                _ => anyhow::bail!("unknown subscription operation"),
            })
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_login_aborts_running_finish_and_synchronously_releases_login_lock() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(chatgpt::ChatGptProvider {
            auth: chatgpt::ChatGptAuth::new(dir.path().join("credentials")).unwrap(),
            transport: polaris_responses::Transport::new(
                Duration::from_secs(5),
                Duration::from_secs(30),
                Default::default(),
            ),
        });
        let attempts = Arc::new(Mutex::new(LoginAttempts::default()));

        let attempt = provider.begin(None).await.unwrap();
        let id = Uuid::new_v4();
        attempts
            .lock()
            .await
            .insert_pending(id, attempt, Duration::from_secs(60));

        // While pending, a second begin must fail because login lock is held.
        assert!(provider.begin(None).await.is_err());

        // Start finish_login in the background (waiting for callback).
        let handle = attempts.lock().await.start_finish(id).unwrap();
        tokio::task::yield_now().await;
        assert!(provider.begin(None).await.is_err());

        // Cancel must stop finish_login and synchronously release the login lock BEFORE returning.
        cancel_login_attempt(&attempts, id).await;

        // Immediately after cancel_login returns, a retry begin must succeed without racing.
        let retry = provider
            .begin(None)
            .await
            .expect("login lock must already be released when cancel_login returns");
        drop(retry);

        let finish_res = handle.await.unwrap();
        assert!(finish_res.is_err());
    }

    #[tokio::test]
    async fn attempts_ttl_prunes_abandoned_pending_login_and_releases_lock() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(chatgpt::ChatGptProvider {
            auth: chatgpt::ChatGptAuth::new(dir.path().join("credentials")).unwrap(),
            transport: polaris_responses::Transport::new(
                Duration::from_secs(5),
                Duration::from_secs(30),
                Default::default(),
            ),
        });
        let attempts = Arc::new(Mutex::new(LoginAttempts::default()));

        let attempt = provider.begin(None).await.unwrap();
        let id = Uuid::new_v4();
        attempts
            .lock()
            .await
            .insert_pending(id, attempt, Duration::from_millis(20));

        assert!(provider.begin(None).await.is_err());
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Pruning expired attempts drops the abandoned attempt and frees the login lock.
        attempts.lock().await.prune_expired(Instant::now());
        let retry = provider
            .begin(None)
            .await
            .expect("expired pending login must release login lock");
        drop(retry);
    }
}
