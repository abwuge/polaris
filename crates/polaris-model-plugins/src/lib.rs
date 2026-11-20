#[cfg(feature = "chatgpt")]
mod chatgpt;
#[cfg(feature = "chatgpt")]
mod chatgpt_client;
#[cfg(feature = "api")]
pub mod genai_client;
#[cfg(any(feature = "api", feature = "chatgpt"))]
mod remote_compaction;

use polaris_runtime::llm::models::ModelProvider;
#[cfg(any(feature = "api", feature = "chatgpt"))]
use polaris_runtime::llm::*;
use std::{path::PathBuf, sync::Arc};

pub fn providers(_home: PathBuf) -> Vec<Arc<dyn ModelProvider>> {
    vec![
        #[cfg(feature = "api")]
        Arc::new(genai_client::ApiProvider),
        #[cfg(feature = "chatgpt")]
        Arc::new(chatgpt::ChatGptProvider(chatgpt::ChatGptAuth::new(_home))),
    ]
}
