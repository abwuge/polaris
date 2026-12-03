mod chatgpt;
mod chatgpt_client;

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result};
use polaris_core::ProviderProfile;
use polaris_runtime::{
    llm::{models::ModelProvider, *},
    plugin_io,
};
use serde_json::json;
use tokio::sync::Mutex;
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    let home = std::env::var_os("POLARIS_HOME").context("missing POLARIS_HOME")?;
    let provider = Arc::new(chatgpt::ChatGptProvider(chatgpt::ChatGptAuth::new(
        home.into(),
    )));
    let attempts = Arc::new(Mutex::new(HashMap::new()));
    plugin_io::serve(move |method, data| {
        let provider = provider.clone();
        let attempts = attempts.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "chatgpt-subscription"]),
                "ready" => json!(provider.ready(&serde_json::from_value(data)?).await?),
                "account" => json!(
                    provider
                        .account(&serde_json::from_value::<String>(data)?)
                        .await?
                ),
                "models" => json!(provider.models(&serde_json::from_value(data)?).await?),
                "sign_out" => json!(
                    provider
                        .sign_out(&serde_json::from_value::<String>(data)?)
                        .await?
                ),
                "forget" => json!(
                    provider
                        .forget(&serde_json::from_value::<String>(data)?)
                        .await?
                ),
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
                "complete" | "complete_visual" | "compact" => {
                    let (profile, request): (ProviderProfile, LlmRequest) =
                        serde_json::from_value(data)?;
                    let client = provider.client(&profile).await?;
                    if method == "compact" {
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
