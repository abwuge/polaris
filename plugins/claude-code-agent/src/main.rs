mod claude;
mod cli;
mod config;
mod session;
mod store;

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use anyhow::{ensure, Context, Result};
use polaris_core::ProviderProfile;
use polaris_plugin_sdk::{
    agent::{AgentAssignment, AgentInput},
    credentials,
    plugin_io,
};
use serde_json::{from_value, json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use config::Config;
use session::{Origin, Session};

struct State {
    config: Arc<Config>,
    data_dir: PathBuf,
    credentials_dir: Option<PathBuf>,
    sessions: HashMap<Uuid, Session>,
    active_keys: HashMap<String, Uuid>,
    key_locks: HashMap<String, Arc<Mutex<()>>>,
}

impl State {
    fn key_lock(&mut self, key: &str) -> Arc<Mutex<()>> {
        self.key_locks
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn take_by_key(&mut self, key: &str) -> Option<Session> {
        let id = self.active_keys.remove(key)?;
        self.sessions.remove(&id)
    }

    fn remove_session(&mut self, id: Uuid) -> Option<Session> {
        self.active_keys.retain(|_, existing| *existing != id);
        self.sessions.remove(&id)
    }

    fn load_api_key(&self, profile_id: &str) -> Option<String> {
        let dir = self.credentials_dir.as_deref()?;
        credentials::read_credential(dir, profile_id).ok().flatten()
    }
}

async fn release_key_lock(state: &Mutex<State>, key: &str, lock: Arc<Mutex<()>>) {
    let mut guard = state.lock().await;
    let should_remove = guard
        .key_locks
        .get(key)
        .is_some_and(|entry| Arc::ptr_eq(entry, &lock) && Arc::strong_count(entry) == 2);
    if should_remove {
        guard.key_locks.remove(key);
    }
    drop(lock);
}

#[tokio::main]
async fn main() -> Result<()> {
    let data: PathBuf = std::env::var_os("POLARIS_PLUGIN_DATA")
        .context("missing POLARIS_PLUGIN_DATA")?
        .into();
    let credentials_dir = std::env::var_os("POLARIS_CREDENTIALS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let state = Arc::new(Mutex::new(State {
        config: Arc::new(Config::defaults()?),
        data_dir: data,
        credentials_dir,
        sessions: HashMap::new(),
        active_keys: HashMap::new(),
        key_locks: HashMap::new(),
    }));
    plugin_io::serve(move |method, params| {
        let state = state.clone();
        async move { rpc(&state, &method, params).await }
    })
    .await
}

async fn rpc(state: &Mutex<State>, method: &str, data: Value) -> Result<Value> {
    Ok(match method {
        "describe" => json!([plugin_io::VERSION, "claude-code-agent"]),
        "configure" => {
            let payload: plugin_io::PluginConfiguration = from_value(data)?;
            ensure!(payload.transport.is_none(), "Claude Code 不接受传输配置");
            let config = Config::parse(payload.settings)?;
            state.lock().await.config = Arc::new(config);
            Value::Null
        }
        "ready" => {
            let _profile: ProviderProfile = from_value(data)?;
            let config = state.lock().await.config.clone();
            json!(cli::ready(&config).await?)
        }
        "models" => {
            let _profile: ProviderProfile = from_value(data)?;
            serde_json::to_value(cli::models())?
        }
        "agent_start" => {
            let (id, profile, assignment): (Uuid, ProviderProfile, AgentAssignment) =
                from_value(data)?;
            let key = assignment.session_key.clone();
            let key_lock = if let Some(k) = key.as_deref() {
                Some(state.lock().await.key_lock(k))
            } else {
                None
            };
            let op_guard = match key_lock.as_ref() {
                Some(lock) => Some(lock.lock().await),
                None => None,
            };
            let result = async {
                let (config, data_dir, api_key, origin, old) = {
                    let mut guard = state.lock().await;
                    let origin = match assignment.fork_from.as_deref() {
                        Some(source_id) => {
                            let source_uuid = Uuid::parse_str(source_id)
                                .context("共同调查会话标识无效")?;
                            let shared = guard
                                .sessions
                                .get(&source_uuid)
                                .and_then(|s| s.shared.clone())
                                .context("共同调查会话已关闭或不可分叉")?;
                            Origin::Branch(shared)
                        }
                        None => Origin::Independent,
                    };
                    let old = key.as_deref().and_then(|k| guard.take_by_key(k));
                    (
                        guard.config.clone(),
                        guard.data_dir.clone(),
                        guard.load_api_key(&profile.id),
                        origin,
                        old,
                    )
                };
                if let Some(old) = old {
                    old.close().await;
                }
                let session =
                    Session::start(assignment, origin, profile, api_key, data_dir, config).await?;
                let mut guard = state.lock().await;
                if let Some(k) = key.clone() {
                    guard.active_keys.insert(k, id);
                }
                guard.sessions.insert(id, session);
                Ok::<_, anyhow::Error>(())
            }
            .await;
            drop(op_guard);
            if let (Some(k), Some(lock)) = (key.as_deref(), key_lock) {
                release_key_lock(state, k, lock).await;
            }
            result?;
            Value::Null
        }
        "agent_start_shared" => {
            let (id, profile, assignment): (Uuid, ProviderProfile, AgentAssignment) =
                from_value(data)?;
            let (config, data_dir, api_key) = {
                let guard = state.lock().await;
                (
                    guard.config.clone(),
                    guard.data_dir.clone(),
                    guard.load_api_key(&profile.id),
                )
            };
            let shared = Arc::new(store::SharedProfile::new()?);
            let session = Session::start(
                assignment,
                Origin::Collect(shared),
                profile,
                api_key,
                data_dir,
                config,
            )
            .await?;
            state.lock().await.sessions.insert(id, session);
            Value::Null
        }
        "agent_input" => {
            let (id, input): (Uuid, AgentInput) = from_value(data)?;
            let guard = state.lock().await;
            let session = guard
                .sessions
                .get(&id)
                .context(polaris_plugin_sdk::agent::AGENT_SESSION_CLOSED)?;
            session.input(input)?;
            Value::Null
        }
        "agent_poll" => {
            let id: Uuid = from_value(data)?;
            let events = {
                let guard = state.lock().await;
                guard
                    .sessions
                    .get(&id)
                    .context(polaris_plugin_sdk::agent::AGENT_SESSION_CLOSED)?
                    .events()
            };
            serde_json::to_value(events.poll().await?)?
        }
        "agent_close" => {
            let id: Uuid = from_value(data)?;
            let (unkeyed, keyed) = {
                let mut guard = state.lock().await;
                match guard.sessions.get(&id).and_then(|s| s.session_key.clone()) {
                    Some(key) => {
                        let lock = guard.key_lock(&key);
                        (None, Some((key, lock)))
                    }
                    None => (guard.remove_session(id), None),
                }
            };
            if let Some(session) = unkeyed {
                session.close().await;
            } else if let Some((key, key_lock)) = keyed {
                let op_guard = key_lock.lock().await;
                let session = state.lock().await.remove_session(id);
                if let Some(session) = session {
                    session.close().await;
                }
                drop(op_guard);
                release_key_lock(state, &key, key_lock).await;
            }
            Value::Null
        }
        "agent_forget" => {
            let key: String = from_value(data)?;
            let (key_lock, data_dir) = {
                let mut guard = state.lock().await;
                (guard.key_lock(&key), guard.data_dir.clone())
            };
            let op_guard = key_lock.lock().await;
            let result = async {
                let old = state.lock().await.take_by_key(&key);
                if let Some(old) = old {
                    old.close().await;
                }
                store::forget(&data_dir, &key)
            }
            .await;
            drop(op_guard);
            release_key_lock(state, &key, key_lock).await;
            result?;
            Value::Null
        }
        other => anyhow::bail!("未知的 Claude Code 插件方法：{other}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    fn test_state(data_dir: PathBuf, cli_path: Option<String>) -> Arc<Mutex<State>> {
        let mut config = Config::defaults().unwrap();
        config.cli_path = cli_path;
        Arc::new(Mutex::new(State {
            config: Arc::new(config),
            data_dir,
            credentials_dir: None,
            sessions: HashMap::new(),
            active_keys: HashMap::new(),
            key_locks: HashMap::new(),
        }))
    }

    fn test_profile() -> Value {
        json!({
            "id": "prof-1",
            "name": "Claude Code",
            "protocol": "claude-code",
            "endpoint": "",
            "default_model": "claude-sonnet-4-6"
        })
    }

    fn test_assignment(key: &str) -> Value {
        json!({
            "model": {"model": "claude-sonnet-4-6", "reasoning_effort": "medium"},
            "instructions": "test",
            "goal": "hello",
            "images": [],
            "tools": [],
            "session_key": key,
            "resume": false,
            "fork_from": null
        })
    }

    #[tokio::test]
    async fn concurrent_agent_start_and_forget_same_key_never_deadlock_or_leak_locks() {
        let tmp = tempfile::tempdir().unwrap();
        // Use a non-existent CLI path so Session::start spawns fast without needing a real CLI;
        // the background task exits cleanly on stop/failure while exercising the full RPC lock table.
        let state = test_state(
            tmp.path().to_path_buf(),
            Some(tmp.path().join("missing-claude").to_string_lossy().into_owned()),
        );
        let profile = test_profile();
        let key = "shared-key-concurrent";

        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();
        let id3 = Uuid::new_v4();

        let (r1, r2, r3) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                rpc(&state, "agent_start", json!([id1, profile, test_assignment(key)])),
                rpc(&state, "agent_start", json!([id2, profile, test_assignment(key)])),
                rpc(&state, "agent_start", json!([id3, profile, test_assignment(key)])),
            )
        })
        .await
        .expect("concurrent agent_start on same session_key must not deadlock");

        r1.unwrap();
        r2.unwrap();
        r3.unwrap();

        {
            let guard = state.lock().await;
            assert_eq!(guard.sessions.len(), 1);
            assert_eq!(guard.active_keys.len(), 1);
            assert!(
                guard.key_locks.is_empty(),
                "key_locks should be reclaimed once all waiters finish"
            );
        }

        // Concurrently race agent_start, agent_close, and agent_forget on the same key.
        let id4 = Uuid::new_v4();
        let active_id = *state.lock().await.active_keys.get(key).unwrap();
        let (c1, c2, c3) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                rpc(&state, "agent_close", json!(active_id)),
                rpc(&state, "agent_forget", json!(key)),
                rpc(&state, "agent_start", json!([id4, profile, test_assignment(key)])),
            )
        })
        .await
        .expect("concurrent close/forget/start must not deadlock");
        c1.unwrap();
        c2.unwrap();
        c3.unwrap();

        // Final forget must cleanly stop any remaining session and leave zero entries in key_locks.
        rpc(&state, "agent_forget", json!(key)).await.unwrap();
        let guard = state.lock().await;
        assert!(guard.sessions.is_empty());
        assert!(guard.active_keys.is_empty());
        assert!(guard.key_locks.is_empty());
    }

    #[tokio::test]
    async fn release_key_lock_keeps_entry_while_other_waiters_hold_reference() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path().to_path_buf(), None);
        let key = "contended-key";

        let lock1 = state.lock().await.key_lock(key);
        let lock2 = state.lock().await.key_lock(key);
        assert!(Arc::ptr_eq(&lock1, &lock2));

        // First waiter releases while second waiter still holds its clone -> map entry must stay.
        release_key_lock(&state, key, lock1).await;
        {
            let guard = state.lock().await;
            let current = guard.key_locks.get(key).expect("entry must remain for waiter");
            assert!(Arc::ptr_eq(current, &lock2));
        }

        // Last waiter releases -> map entry must be reclaimed.
        release_key_lock(&state, key, lock2).await;
        assert!(state.lock().await.key_locks.is_empty());
    }
}
