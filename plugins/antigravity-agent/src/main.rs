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
    llm::models::AccountLoginMode,
    plugin_io,
};
use serde_json::{from_value, json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use account::Registration;
use config::Config;
use session::{Origin, Session};

enum PendingLogin {
    Reused(String),
    Completed,
    Cli(Arc<cli::PendingCliLogin>),
}

struct ActiveLogin {
    attempt: Uuid,
    kind: PendingLogin,
}

async fn cancel_active_login(active: Option<ActiveLogin>) {
    if let Some(ActiveLogin {
        kind: PendingLogin::Cli(cli_login),
        ..
    }) = active
    {
        cli_login.cancel().await;
    }
}

struct State {
    config: Arc<Config>,
    data_dir: PathBuf,
    registration: Registration,
    pending_login: Option<ActiveLogin>,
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
        pending_login: None,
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
        "begin_login" | "begin_login_mode" => {
            let (provider_id, mode): (Option<String>, Option<AccountLoginMode>) =
                if method == "begin_login_mode" {
                    let (id, mode): (Option<String>, AccountLoginMode) = from_value(data)?;
                    (id, Some(mode))
                } else {
                    (from_value(data)?, None)
                };
            let (attempt, config, previous) = {
                let mut state = state.lock().await;
                let attempt = if mode.is_some() {
                    state.registration.begin_with_mode(provider_id, true)?
                } else {
                    state.registration.begin(provider_id)?
                };
                let config = state.config.clone();
                let previous = state.pending_login.take();
                (attempt, config, previous)
            };
            cancel_active_login(previous).await;

            let started = match cli::start_login(&config, mode).await {
                Ok(started) => started,
                Err(err) => {
                    state.lock().await.registration.cancel_attempt(attempt);
                    return Err(err);
                }
            };

            let (url, needs_code, detected_email, kind) = match started {
                cli::LoginStart::Reused(email) => (
                    String::new(),
                    false,
                    Some(email.clone()),
                    PendingLogin::Reused(email),
                ),
                cli::LoginStart::Completed => {
                    (String::new(), false, None, PendingLogin::Completed)
                }
                cli::LoginStart::Pending(cli_login) => {
                    let url = cli_login.url().to_owned();
                    let needs_code = cli_login.needs_code();
                    (url, needs_code, None, PendingLogin::Cli(Arc::new(cli_login)))
                }
            };

            let active = ActiveLogin { attempt, kind };
            let stale_login = {
                let mut state = state.lock().await;
                if state.registration.check_attempt(attempt).is_ok() {
                    state.pending_login = Some(active);
                    None
                } else {
                    Some(active)
                }
            };
            if let Some(stale) = stale_login {
                cancel_active_login(Some(stale)).await;
                bail!("此登录请求已失效，请重新连接");
            }
            json!([attempt, url, needs_code, detected_email])
        }
        "submit_login_code" => {
            let (attempt, code): (Uuid, String) = from_value(data)?;
            let cli_login = {
                let state = state.lock().await;
                state.registration.check_attempt(attempt)?;
                match &state.pending_login {
                    Some(ActiveLogin {
                        attempt: current,
                        kind: PendingLogin::Cli(cli_login),
                    }) if *current == attempt => cli_login.clone(),
                    _ => bail!("当前登录方式不需要输入授权码"),
                }
            };
            ensure!(cli_login.needs_code(), "当前登录方式不需要输入授权码");
            cli_login.submit_code(&code).await?;
            Value::Null
        }
        "cancel_login" => {
            let attempt: Uuid = from_value(data)?;
            let cancelled = {
                let mut state = state.lock().await;
                state.registration.cancel_attempt(attempt);
                match state.pending_login.as_ref() {
                    Some(active) if active.attempt == attempt => state.pending_login.take(),
                    _ => None,
                }
            };
            cancel_active_login(cancelled).await;
            Value::Null
        }
        "finish_login" => {
            let id: Uuid = from_value(data)?;
            let (config, pending) = {
                let state = state.lock().await;
                state.registration.check_attempt(id)?;
                let pending = match &state.pending_login {
                    Some(ActiveLogin {
                        attempt,
                        kind: PendingLogin::Reused(email),
                    }) if *attempt == id => PendingLogin::Reused(email.clone()),
                    Some(ActiveLogin {
                        attempt,
                        kind: PendingLogin::Completed,
                    }) if *attempt == id => PendingLogin::Completed,
                    Some(ActiveLogin {
                        attempt,
                        kind: PendingLogin::Cli(cli_login),
                    }) if *attempt == id => PendingLogin::Cli(cli_login.clone()),
                    _ => bail!("此登录请求已失效，请重新连接"),
                };
                (state.config.clone(), pending)
            };

            let outcome = async {
                let email = match pending {
                    PendingLogin::Reused(email) => email,
                    PendingLogin::Completed => cli::signed_in_email(&config).await?,
                    PendingLogin::Cli(cli_login) => cli_login.wait(&config).await?,
                };
                Registration::complete_connect(email, &config).await
            }
            .await;

            let mut state = state.lock().await;
            if state
                .pending_login
                .as_ref()
                .is_some_and(|active| active.attempt == id)
            {
                state.pending_login = None;
            }
            let (email, models) = match outcome {
                Ok(result) => result,
                Err(err) => {
                    state.registration.cancel_attempt(id);
                    return Err(err);
                }
            };
            json!(state.registration.finish(id, email, models)?)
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
            let result = if method == "models" {
                cli::verify(&email, &config).await?;
                json!(acp::models(&config).await?)
            } else {
                let (_, usage) = tokio::try_join!(
                    cli::verify(&email, &config),
                    cli::usage(&config),
                )?;
                usage
            };
            state.lock().await.registration.email(&id)?;
            result
        }
        "sign_out" | "forget" => {
            let id = from_value::<String>(data)?;
            let (sessions, cancelled_login) = {
                let mut state = state.lock().await;
                if state.registration.disconnect(&id, method == "forget")? {
                    state.active_keys.clear();
                    (
                        std::mem::take(&mut state.sessions),
                        state.pending_login.take(),
                    )
                } else {
                    (HashMap::new(), None)
                }
            };
            cancel_active_login(cancelled_login).await;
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
