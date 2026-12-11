//! Runtime request orchestration and shared model contracts.
pub mod models;
pub(crate) mod allowance;
pub(crate) mod capacity;
pub(crate) mod retry;
pub(crate) mod durable;
#[cfg(test)]
pub(crate) mod native_fixture;
pub use polaris_plugin_sdk::llm::*;

// Only explicit revocation or an explicitly selected non-native compaction
// can invalidate an already committed prefix. Ordinary retrieval and
// budgeting cannot grant this capability.
tokio::task_local! {
    pub(crate) static AUTHORIZED_REPLAY_RESET: &'static str;
}


pub(crate) fn needs_media_count(logical: &[serde_json::Value], replay: Option<&ReplayHistory>) -> bool {
    // Media references can be much shorter than their visual/audio token cost.
    // Inspect typed content only. Quoting a media-shaped JSON string is text.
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
    if logical.iter().any(media) { return true; }
    replay.filter(|prev| logical.starts_with(&prev.logical_input)).is_some_and(|prev| {
        let used = if logical.len() == prev.logical_input.len() { prev.sent_len } else { prev.input.len() };
        prev.input.get(..used).unwrap_or(&prev.input).iter().any(media)
    })
}

/// Timeline of messages added by a request wrapper between execution steps.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct PromptHistory {
    context_hash: String,
    base_hashes: Vec<String>,
    entries: Vec<(usize, Message)>,
}

impl PromptHistory {
    pub(crate) fn needs_reset(&self, request: &LlmRequest) -> bool {
        !self.context_hash.is_empty() && (self.context_hash != Self::context_hash(request)
            || !Self::hashes(request).starts_with(&self.base_hashes))
    }

    #[cfg(test)]
    pub(crate) fn added_chars(&self) -> usize {
        self.entries.iter().map(|(_, message)| message.content.chars().count()).sum()
    }

    pub(crate) fn added_bytes(&self) -> usize {
        self.entries.iter().map(|(_, message)| message.content.len()).sum()
    }

    pub(crate) fn same_input(&self, request: &LlmRequest) -> bool {
        self.base_hashes.len() == request.messages.len() && !self.needs_reset(request)
    }

    fn context_hash(request: &LlmRequest) -> String {
        crate::util::hash(&serde_json::to_string(&request.context_items).expect("serialize context items"))
    }

    fn hashes(request: &LlmRequest) -> Vec<String> {
        request.messages.iter().map(|message| {
            crate::util::hash(&serde_json::to_string(message).expect("serialize message"))
        }).collect()
    }

    pub(crate) fn record(&mut self, request: &LlmRequest, content: String) {
        self.record_images(request, content, Vec::new());
    }

    pub(crate) fn record_images(&mut self, request: &LlmRequest, content: String, images: Vec<polaris_core::ImageAttachment>) {
        self.entries.push((
            request.messages.len(),
            Message {
                role: Role::User,
                content,
                images,
            },
        ));
    }

    pub(crate) fn apply(&mut self, request: &mut LlmRequest) {
        self.context_hash = Self::context_hash(request);
        self.base_hashes = Self::hashes(request);
        if self.entries.is_empty() {
            return;
        }

        let mut base = std::mem::take(&mut request.messages).into_iter();
        let mut start = 0;
        request.messages.reserve(self.base_hashes.len() + self.entries.len());
        for (end, entry) in &self.entries {
            request.messages.extend(base.by_ref().take(end - start));
            request.messages.push(entry.clone());
            start = *end;
        }
        request.messages.extend(base);
    }
}
