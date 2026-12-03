//! Runtime request orchestration and shared model contracts.
pub mod models;
pub(crate) mod retry;
pub use polaris_plugin_sdk::llm::*;

/// Timeline of messages added by a request wrapper between execution steps.
#[derive(Default)]
pub(crate) struct PromptHistory {
    context_items: Vec<serde_json::Value>,
    base_len: usize,
    first_message: Option<String>,
    entries: Vec<(usize, Message)>,
}

impl PromptHistory {
    pub(crate) fn needs_reset(&self, request: &LlmRequest) -> bool {
        self.context_items != request.context_items
            || request.messages.len() < self.base_len
            || self.first_message.as_deref()
                != request
                    .messages
                    .first()
                    .map(|message| message.content.as_str())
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
        if self.context_items != request.context_items {
            self.context_items.clone_from(&request.context_items);
        }
        self.base_len = request.messages.len();
        let first_message = request
            .messages
            .first()
            .map(|message| message.content.as_str());
        if self.first_message.as_deref() != first_message {
            self.first_message = first_message.map(str::to_owned);
        }
        if self.entries.is_empty() {
            return;
        }

        let mut base = std::mem::take(&mut request.messages).into_iter();
        let mut start = 0;
        request.messages.reserve(self.base_len + self.entries.len());
        for (end, entry) in &self.entries {
            request.messages.extend(base.by_ref().take(end - start));
            request.messages.push(entry.clone());
            start = *end;
        }
        request.messages.extend(base);
    }
}
