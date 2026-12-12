pub mod catalog;
pub mod genai_client;

use polaris_plugin_sdk::llm::models::ModelProvider;
use polaris_plugin_sdk::llm::*;
use std::{path::PathBuf, sync::Arc};

pub fn providers(home: PathBuf) -> Vec<Arc<dyn ModelProvider>> {
    vec![
        Arc::new(genai_client::ApiProvider {
            credentials: home.join("credentials"),
        }),
    ]
}
