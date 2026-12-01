mod embedding;

use std::sync::Arc;

use anyhow::{Context, Result};
use polaris_core::EmbeddingSettings;
use polaris_runtime::plugin_io;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Embed {
    settings: EmbeddingSettings,
    texts: Vec<String>,
    query: bool,
}

#[derive(Deserialize)]
struct Prepare {
    settings: EmbeddingSettings,
    retry: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let home = std::env::var_os("POLARIS_HOME").context("missing POLARIS_HOME")?;
    let embeddings = Arc::new(embedding::Embeddings::new(home.into()));
    plugin_io::serve(move |method, data| {
        let embeddings = embeddings.clone();
        async move {
            Ok(match method.as_str() {
                "describe" => json!([plugin_io::VERSION, "local-memory-embeddings"]),
                "prepare" => {
                    let Prepare { settings, retry } = serde_json::from_value(data)?;
                    if retry {
                        embeddings.retry(&settings);
                    } else {
                        embeddings.ensure(&settings);
                    }
                    json!(embeddings.status())
                }
                "embed" => {
                    let Embed {
                        settings,
                        texts,
                        query,
                    } = serde_json::from_value(data)?;
                    json!(embeddings
                        .embed(&settings, texts, query)
                        .await
                        .map_err(anyhow::Error::msg)?)
                }
                _ => anyhow::bail!("unknown embedding operation"),
            })
        }
    })
    .await
}
