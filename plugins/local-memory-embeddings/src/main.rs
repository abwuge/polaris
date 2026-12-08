mod embedding;

use std::sync::Arc;
use anyhow::{Context, Result};
use polaris_plugin_sdk::{
    embedding::{EmbeddingBatch, EmbeddingRequest},
    plugin_io::{self, PluginConfiguration},
};
use serde_json::json;
use tokio::sync::RwLock;

#[tokio::main]
async fn main() -> Result<()> {
    let home = std::env::var_os("POLARIS_PLUGIN_DATA").context("missing POLARIS_PLUGIN_DATA")?;
    let embeddings = Arc::new(embedding::Embeddings::new(home.into()));
    let config = Arc::new(RwLock::new(embedding::LocalConfig::default()));
    plugin_io::serve(move |method, data| {
        let embeddings = embeddings.clone();
        let config = config.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "local-memory-embeddings"]),
                "guarantees_zero_tokens" => json!(true),
                "configure" => {
                    let payload: PluginConfiguration = serde_json::from_value(data)?;
                    let next = embedding::LocalConfig {
                        model_dir: payload.settings.get("model-dir").context("missing model-dir setting")?.clone(),
                    };
                    let mut current = config.write().await;
                    if *current != next {
                        embeddings.deactivate();
                        *current = next;
                    }
                    json!(null)
                }
                "prepare" => {
                    let retry: bool = serde_json::from_value(data)?;
                    let settings = config.read().await;
                    if retry {
                        embeddings.retry(&settings);
                    } else {
                        embeddings.ensure(&settings);
                    }
                    json!(embeddings.status())
                }
                "deactivate" => {
                    embeddings.deactivate();
                    json!(null)
                }
                "embed" => {
                    let request: EmbeddingRequest = serde_json::from_value(data)?;
                    let settings = config.read().await.clone();
                    let vectors = embeddings.embed(&settings, request.texts, request.query).await.map_err(anyhow::Error::msg)?;
                    json!(EmbeddingBatch { vectors, tokens: 0 })
                }
                _ => anyhow::bail!("unknown embedding operation"),
            })
        }
    }).await
}
