mod account;
mod acp;
mod cli;
mod config;
mod mcp;
mod session;
mod store;

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use anyhow::{bail, ensure, Context, Result};
use polaris_core::ProviderProfile;
use polaris_plugin_sdk::{
    agent::{AgentAssignment, AgentInput},
    plugin_io,
};
use serde_json::{from_value, json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use account::Registration;
use config::Config;
use session::{Origin, Session};

struct State {
    config: Arc<Config>,
    data_dir: PathBuf,
    registration: Registration,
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
}

#[tokio::main]
async fn main() -> Result<()> {
    let data: PathBuf = std::env::var_os("POLARIS_PLUGIN_DATA")
        .context("missing POLARIS_PLUGIN_DATA")?
        .into();
    let state = Arc::new(Mutex::new(State {
        config: Arc::new(Config::defaults()?),
        registration: Registration::load(data.clone())?,
        data_dir: data,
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
        "describe" => json!([plugin_io::VERSION, "antigravity-agent"]),
        "configure" => {
            let payload: plugin_io::PluginConfiguration = from_value(data)?;
            ensure!(payload.transport.is_none(), "Antigravity 不接受传输配置");
            let config = Config::parse(payload.settings)?;
            state.lock().await.config = Arc::new(config);
            Value::Null
        }
        "begin_login" => {
            let id = state.lock().await.registration.begin(from_value(data)?)?;
            json!([id, ""])
        }
        "finish_login" => {
            let id = from_value(data)?;
            let config = {
                let state = state.lock().await;
                state.registration.check_attempt(id)?;
                state.config.clone()
            };
            let (email, models) = Registration::connect(&config).await?;
            json!(state.lock().await.registration.finish(id, email, models)?)
        }
        "ready" | "account" => {
            let id = if method == "ready" {
                from_value::<ProviderProfile>(data)?.id
            } else {
                from_value(data)?
            };
            let (account, config) = {
                let state = state.lock().await;
                (state.registration.account(&id), state.config.clone())
            };
            let status = match account {
                Some(account) => Some(account.status(&config).await),
                None => None,
            };
            if method == "ready" {
                json!(status.is_some_and(|a| a.authorized))
            } else {
                json!(status)
            }
        }
        "models" | "agent_usage" => {
            let id = if method == "models" {
                from_value::<ProviderProfile>(data)?.id
            } else {
                from_value(data)?
            };
            let (email, config) = {
                let state = state.lock().await;
                (state.registration.email(&id)?, state.config.clone())
            };
            cli::verify(&email, &config).await?;
            let result = if method == "models" {
                json!(acp::models(&config).await?)
            } else {
                cli::usage(&config).await?
            };
            state.lock().await.registration.email(&id)?;
            result
        }
        "sign_out" | "forget" => {
            let id = from_value::<String>(data)?;
            let sessions = {
                let mut state = state.lock().await;
                if state.registration.disconnect(&id, method == "forget")? {
                    state.active_keys.clear();
                    std::mem::take(&mut state.sessions)
                } else {
                    HashMap::new()
                }
            };
            futures_util::future::join_all(sessions.into_values().map(Session::close)).await;
            // Disconnecting Polaris must never revoke a shared agy login.
            if method == "forget" {
                Value::Null
            } else {
                json!(false)
            }
        }
        "agent_start" | "agent_start_shared" => {
            let (id, profile, assignment): (Uuid, ProviderProfile, AgentAssignment) =
                from_value(data)?;
            ensure!(
                profile.protocol == "antigravity",
                "Antigravity 连接类型不匹配"
            );
            let origin = if method == "agent_start_shared" {
                ensure!(assignment.fork_from.is_none() && !assignment.resume && assignment.session_key.is_none(),
                    "公共会话须独立创建");
                ensure!(assignment.tools.iter().all(|t|
                    matches!(t["name"].as_str(), Some("read" | "inspect"))), "公共会话仅允许读取工作区");
                Origin::Collect(Arc::new(store::SharedProfile::new(assignment.model.clone())?))
            } else if let Some(source) = &assignment.fork_from {
                ensure!(!assignment.resume && assignment.session_key.is_some(), "分叉需要新的持久化角色");
                let source = Uuid::parse_str(source)?;
                let state = state.lock().await;
                Origin::Branch(state.sessions.get(&source)
                    .and_then(|s| s.shared.clone()).context("公共会话已失效")?)
            } else {
                Origin::Independent
            };
            let session_key = assignment.session_key.clone();
            let key_guard = if let Some(key) = &session_key {
                let (existing, lock) = {
                    let mut state = state.lock().await;
                    if matches!(origin, Origin::Branch(_)) {
                        ensure!(!state.active_keys.contains_key(key), "分叉会话标识已在使用");
                    }
                    (state.take_by_key(key), state.key_lock(key))
                };
                if let Some(old) = existing {
                    old.close().await;
                }
                Some(lock.lock_owned().await)
            } else {
                None
            };
            let mut state = state.lock().await;
            ensure!(!state.sessions.contains_key(&id), "Antigravity 会话重复");
            let email = state.registration.email(&profile.id)?;
            let data_dir = state.data_dir.clone();
            let session = Session::start(
                assignment,
                origin,
                email,
                data_dir,
                profile.id,
                key_guard,
                state.config.clone(),
            )
            .await?;
            state.sessions.insert(id, session);
            if let Some(key) = session_key {
                state.active_keys.insert(key, id);
            }
            Value::Null
        }
        "agent_poll" => {
            let id: Uuid = from_value(data)?;
            let events = state
                .lock()
                .await
                .sessions
                .get(&id)
                .context(session::CLOSED)?
                .events();
            json!(events.poll().await?)
        }
        "agent_input" => {
            let (id, input): (Uuid, AgentInput) = from_value(data)?;
            state
                .lock()
                .await
                .sessions
                .get(&id)
                .context(session::CLOSED)?
                .input(input)?;
            Value::Null
        }
        "agent_close" => {
            let id: Uuid = from_value(data)?;
            let session = state.lock().await.remove_session(id);
            if let Some(session) = session {
                session.close().await
            }
            Value::Null
        }
        "agent_forget" => {
            let key: String = from_value(data)?;
            let (existing, lock, data_dir) = {
                let mut state = state.lock().await;
                let existing = state.take_by_key(&key);
                let lock = state.key_lock(&key);
                let data_dir = state.data_dir.clone();
                (existing, lock, data_dir)
            };
            if let Some(old) = existing {
                old.close().await;
            }
            let _guard = lock.lock_owned().await;
            store::forget(&data_dir, &key)?;
            state.lock().await.key_locks.remove(&key);
            Value::Null
        }
        _ => bail!("Antigravity 不支持此操作"),
    })
}
