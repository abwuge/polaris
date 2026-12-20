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
            let (config, data_dir, api_key, origin, old, key_lock) = {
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
                let key_lock = key.as_deref().map(|k| guard.key_lock(k));
                (
                    guard.config.clone(),
                    guard.data_dir.clone(),
                    guard.load_api_key(&profile.id),
                    origin,
                    old,
                    key_lock,
                )
            };
            if let Some(old) = old {
                old.close().await;
            }
            let key_guard = match key_lock {
                Some(lock) => Some(lock.lock_owned().await),
                None => None,
            };
            let session =
                Session::start(assignment, origin, profile, api_key, data_dir, key_guard, config)
                    .await?;
            let mut guard = state.lock().await;
            if let Some(k) = key {
                guard.active_keys.insert(k, id);
            }
            guard.sessions.insert(id, session);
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
                None,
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
            let session = state.lock().await.remove_session(id);
            if let Some(session) = session {
                session.close().await;
            }
            Value::Null
        }
        "agent_forget" => {
            let key: String = from_value(data)?;
            let (old, key_lock, data_dir) = {
                let mut guard = state.lock().await;
                let old = guard.take_by_key(&key);
                let lock = guard.key_lock(&key);
                (old, lock, guard.data_dir.clone())
            };
            if let Some(old) = old {
                old.close().await;
            }
            let _guard = key_lock.lock_owned().await;
            store::forget(&data_dir, &key)?;
            state.lock().await.key_locks.remove(&key);
            Value::Null
        }
        other => anyhow::bail!("未知的 Claude Code 插件方法：{other}"),
    })
}
