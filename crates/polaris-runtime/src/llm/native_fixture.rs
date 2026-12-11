//! Strict native provider fixture: records actual logical and physical prefixes.
use super::*;
use serde_json::json;
use std::{collections::VecDeque, sync::Mutex};

#[derive(Default)]
pub(crate) struct NativeFixture {
    pub requests: Mutex<Vec<LlmRequest>>,
    pub windows: Mutex<Vec<ReplayHistory>>,
    pub compactions: Mutex<Vec<LlmRequest>>,
    pub answers: Mutex<VecDeque<String>>,
}

#[async_trait::async_trait]
impl LlmClient for NativeFixture {
    fn uses_remote_compaction(&self, _: &ModelId) -> bool { true }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let logical_input = request.response_input();
        let mut input = match &request.replay {
            Some(prior) => {
                let suffix = logical_input.strip_prefix(prior.logical_input.as_slice())
                    .expect("provider received mismatching original replay");
                let mut input = prior.input.clone();
                if suffix.is_empty() { input.truncate(prior.sent_len); }
                input.extend_from_slice(suffix);
                input
            }
            None => logical_input.clone(),
        };
        let sent_len = input.len();
        let text = self.answers.lock().unwrap().pop_front().unwrap_or_else(|| "fixture answer".into());
        input.push(json!({"type":"reasoning","encrypted_content":"original fixture reasoning"}));
        input.push(json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}));
        let replay = ReplayHistory {
            scope: "fixture".into(),
            parameters: json!({"model":request.model.0,"prompt_cache_key":request.prompt_cache_key}),
            logical_input, input, sent_len,
        };
        self.requests.lock().unwrap().push(request);
        self.windows.lock().unwrap().push(replay.clone());
        Ok(LlmResponse { text, replay: Some(replay), usage: TokenUsage {
            input_tokens: 100, output_tokens: 10, ..Default::default()
        } })
    }

    async fn compact(&self, request: LlmRequest) -> Result<CompactResponse,LlmError> {
        assert_eq!(request.replay.as_ref(), self.windows.lock().unwrap().last());
        assert!(request.messages.is_empty() && request.context_items.is_empty() && request.system.is_none());
        self.compactions.lock().unwrap().push(request);
        Ok(CompactResponse {
            output: vec![json!({"type":"compaction","encrypted_content":"provider fixture compacted","retained_field":true})],
            usage: TokenUsage { input_tokens:100, output_tokens:10, cached_input_tokens:Some(90), ..Default::default() }
        })
    }
}
