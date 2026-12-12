mod account;
mod acp;
mod cli;
mod mcp;
mod session;

use std::{collections::HashMap, sync::Arc};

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
use session::Session;

struct State {
    registration: Registration,
    sessions: HashMap<Uuid, Session>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let data = std::env::var_os("POLARIS_PLUGIN_DATA").context("missing POLARIS_PLUGIN_DATA")?;
    let state = Arc::new(Mutex::new(State {
        registration: Registration::load(data.into())?,
        sessions: HashMap::new(),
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
        "begin_login" => {
            let id = state.lock().await.registration.begin(from_value(data)?)?;
            json!([id, ""])
        }
        "finish_login" => {
            let id = from_value(data)?;
            state.lock().await.registration.check_attempt(id)?;
            let (email, models) = Registration::connect().await?;
            json!(state.lock().await.registration.finish(id, email, models)?)
        }
        "ready" | "account" => {
            let id = if method == "ready" {
                from_value::<ProviderProfile>(data)?.id
            } else {
                from_value(data)?
            };
            let account = state.lock().await.registration.account(&id);
            let status = match account {
                Some(account) => Some(account.status().await),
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
            let email = state.lock().await.registration.email(&id)?;
            cli::verify(&email).await?;
            let result = if method == "models" {
                json!(acp::models().await?)
            } else {
                cli::usage().await?
            };
            state.lock().await.registration.email(&id)?;
            result
        }
        "sign_out" | "forget" => {
            let id = from_value::<String>(data)?;
            let sessions = {
                let mut state = state.lock().await;
                if state.registration.disconnect(&id, method == "forget")? {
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
        "agent_start" => {
            let (id, profile, assignment): (Uuid, ProviderProfile, AgentAssignment) =
                from_value(data)?;
            ensure!(
                profile.protocol == "antigravity",
                "Antigravity 连接类型不匹配"
            );
            let mut state = state.lock().await;
            ensure!(!state.sessions.contains_key(&id), "Antigravity 会话重复");
            let email = state.registration.email(&profile.id)?;
            let session = Session::start(assignment, email).await?;
            state.sessions.insert(id, session);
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
            let session = state.lock().await.sessions.remove(&id);
            if let Some(session) = session {
                session.close().await
            }
            Value::Null
        }
        _ => bail!("Antigravity 不支持此操作"),
    })
}
