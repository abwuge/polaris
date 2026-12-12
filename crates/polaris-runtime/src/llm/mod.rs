//! Runtime request orchestration and shared model contracts.
pub mod models;
pub(crate) mod agent_evidence;
pub(crate) mod allowance;
pub(crate) mod capacity;
pub(crate) mod retry;
pub(crate) mod durable;
pub(crate) mod pipeline;
#[cfg(test)]
pub(crate) mod native_fixture;
pub use polaris_plugin_sdk::llm::*;

pub(crate) fn needs_media_count(items: &[serde_json::Value], replay: Option<&ReplayHistory>) -> bool {
    fn media(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Array(parts) => parts.iter().any(media),
            serde_json::Value::Object(item) => {
                matches!(item.get("type").and_then(|v| v.as_str()), Some(
                    "input_image" | "image_url" | "input_audio" | "input_file" |
                    "input_video" | "computer_screenshot" | "image_generation_call"
                )) || item.get("content").is_some_and(media) || item.get("output").is_some_and(media)
            }
            _ => false,
        }
    }
    items.iter().any(media) || replay.is_some_and(|prefix| prefix.input.iter().any(media))
}
