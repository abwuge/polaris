mod chatgpt;
mod chatgpt_client;

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result};
use polaris_core::ProviderProfile;
use polaris_plugin_sdk::{
    llm::{models::{ModelBinding, ModelProvider}, *},
    plugin_io,
};
use serde_json::json;
use tokio::sync::Mutex;
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    let home = std::env::var_os("POLARIS_CREDENTIALS_DIR").context("missing POLARIS_CREDENTIALS_DIR")?;
    let policy = plugin_io::WorkerPolicy::from_host()?;
    let provider = Arc::new(chatgpt::ChatGptProvider {
        auth: chatgpt::ChatGptAuth::new(home.into())?,
        transport: polaris_responses::Transport::new(policy.model_connect, policy.model_idle, policy.repetition),
    });
    let attempts = Arc::new(Mutex::new(HashMap::new()));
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
                    let attempt = provider.begin(serde_json::from_value(data)?).await?;
                    let id = Uuid::new_v4();
                    let url = attempt.url.clone();
                    attempts.lock().await.insert(id, attempt);
                    json!([id, url])
                }
                "finish_login" => {
                    let id = serde_json::from_value::<Uuid>(data)?;
                    let attempt = attempts
                        .lock()
                        .await
                        .remove(&id)
                        .context("login attempt not found")?;
                    json!(attempt.finish.await?)
                }
                "cancel_login" => {
                    let id = serde_json::from_value::<Uuid>(data)?;
                    attempts.lock().await.remove(&id);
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
