mod embedding;
mod process;

use std::{path::PathBuf, sync::{Arc, OnceLock}};
use anyhow::{Context, Result};
use polaris_plugin_sdk::{
    embedding::{EmbeddingBatch, EmbeddingRequest},
    plugin_io::{self, PluginConfiguration},
};
use serde_json::json;
use tokio::sync::RwLock;

struct Runtime {
    settings: embedding::LocalConfig,
    embeddings: process::EncoderProcess,
}
impl Runtime {
    fn new(home: &std::path::Path, settings: embedding::LocalConfig) -> Self {
        Self { settings, embeddings: process::EncoderProcess::new(home.to_path_buf()) }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--encoder") {
        return serve_encoder().await;
    }
    let home = PathBuf::from(std::env::var_os("POLARIS_PLUGIN_DATA").context("missing POLARIS_PLUGIN_DATA")?);
    let current = Arc::new(RwLock::new(Arc::new(Runtime::new(&home, embedding::LocalConfig::default()))));
    plugin_io::serve(move |method, data| {
        let current = current.clone();
        let home = home.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "local-memory-embeddings"]),
                "guarantees_zero_tokens" => json!(true),
                "configure" => {
                    let payload: PluginConfiguration = serde_json::from_value(data)?;
                    let next = embedding::LocalConfig::parse(&payload.settings).map_err(anyhow::Error::msg)?;
                    let old = {
                        let mut active = current.write().await;
                        if active.settings == next { None } else {
                            Some(std::mem::replace(&mut *active, Arc::new(Runtime::new(&home, next))))
                        }
                    };
                    if let Some(old) = old { old.embeddings.deactivate().await; }
                    json!(null)
                }
                "prepare" => {
                    let retry: bool = serde_json::from_value(data)?;
                    let active = current.read().await.clone();
                    json!(active.embeddings.prepare(&active.settings, retry))
                }
                "deactivate" => {
                    let old = {
                        let mut active = current.write().await;
                        let next = Arc::new(Runtime::new(&home, active.settings.clone()));
                        std::mem::replace(&mut *active, next)
                    };
                    old.embeddings.deactivate().await;
                    json!(null)
                }
                "embed" => {
                    let request: EmbeddingRequest = serde_json::from_value(data)?;
                    let active = current.read().await.clone();
                    json!(active.embeddings.embed(&active.settings, request).await?)
                }
                _ => anyhow::bail!("unknown embedding operation"),
            })
        }
    }).await
}

async fn serve_encoder() -> Result<()> {
    let encoder = Arc::new(OnceLock::<embedding::Encoder>::new());
    plugin_io::serve(move |method, data| {
        let encoder = encoder.clone();
        async move {
            Ok(match method.as_str() {
                "initialize" => {
                    anyhow::ensure!(encoder.get().is_none(), "encoder already initialized");
                    let init: process::Initialize = serde_json::from_value(data)?;
                    let loaded = embedding::Encoder::new(init.dir, init.settings).await.map_err(anyhow::Error::msg)?;
                    anyhow::ensure!(encoder.set(loaded).is_ok(), "encoder already initialized");
                    json!(null)
                }
                "embed" => {
                    let request: EmbeddingRequest = serde_json::from_value(data)?;
                    let current = encoder.get().context("encoder not initialized")?;
                    let vectors = current.embed(request.texts, request.query).await.map_err(anyhow::Error::msg)?;
                    json!(EmbeddingBatch { vectors, tokens: 0 })
                }
                _ => anyhow::bail!("unknown encoder operation"),
            })
        }
    }).await
}
