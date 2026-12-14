pub mod catalog;
pub mod genai_client;

use polaris_plugin_sdk::llm::models::ModelProvider;
use polaris_plugin_sdk::llm::*;
use std::{path::PathBuf, sync::Arc};

pub fn providers(
    home: PathBuf,
    tuning: tokio::sync::watch::Receiver<polaris_core::RuntimeTuning>,
) -> Vec<Arc<dyn ModelProvider>> {
    vec![Arc::new(genai_client::ApiProvider::new(home.join("credentials"), tuning))]
}
