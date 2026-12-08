//! Runtime request orchestration and shared model contracts.
pub mod models;
pub(crate) mod allowance;
pub(crate) mod capacity;
pub(crate) mod retry;
pub(crate) mod durable;
pub use polaris_plugin_sdk::llm::*;

/// Timeline of messages added by a request wrapper between execution steps.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct PromptHistory {
    context_hash: String,
    base_hashes: Vec<String>,
    entries: Vec<(usize, Message)>,
}

impl PromptHistory {
    pub(crate) fn needs_reset(&self, request: &LlmRequest) -> bool {
        self.context_hash != Self::context_hash(request)
            || !Self::hashes(request).starts_with(&self.base_hashes)
    }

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
