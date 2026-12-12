//! Remaining context for optional evidence. UTF-8 bytes are a conservative
//! proxy when a connection exposes no exact tokenizer. They are never reported
//! as provider-billed tokens. Published input and combined limits are distinct.
use crate::llm::LlmRequest;
use polaris_core::ModelLimits;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Room {
    pub chars: u32,
    pub bytes: u32,
}
impl Default for Room {
    fn default() -> Self { Self { chars: u32::MAX, bytes: u32::MAX } }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ObservedContext {
    pub model: String,
    pub system_hash: String,
    /// Size of the logical business input before optional evidence was added.
    pub base_bytes: u32,
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// Empirical byte bounds apply only to a compatible logical prefix. These
    /// are observations, not advertised context lengths or billing data.
    #[serde(default)]
    pub accepted_total: Option<u32>,
    #[serde(default)]
    pub rejected_total: Option<u32>,
    #[serde(default)]
    pub context_rejections: u32,
}
impl ObservedContext {
    pub fn base_bytes(request: &LlmRequest) -> u32 {
        let input = serde_json::to_vec(&request.response_input()).map_or(u32::MAX, |b| u32::try_from(b.len()).unwrap_or(u32::MAX));
        input.saturating_add(tool_bytes(request))
    }
}
fn tool_bytes(request: &LlmRequest) -> u32 {
    if request.tools.is_empty() { return 0; }
    serde_json::to_vec(&request.tools).map_or(u32::MAX, |b| u32::try_from(b.len()).unwrap_or(u32::MAX))
}
impl Room {
    pub fn for_request(request: &LlmRequest, limits: Option<ModelLimits>, ceiling: Option<u32>, observed: Option<&ObservedContext>) -> Self {
        let mut room = Self { chars: ceiling.unwrap_or(u32::MAX), ..Self::default() };
        let Some(limits) = limits else { return room; };
        let compatible = observed.filter(|o|o.input_tokens>0 && o.model==request.model.id);
        let mut visible=request.response_input();
        // The window owner already holds the unchanged developer instruction.
        if request.system.is_some() && compatible.is_some_and(|o|o.system_hash==crate::util::hash(request.system.as_deref().unwrap_or_default())) {visible.remove(0);}
        let input=serde_json::to_vec(&visible).map_or(u32::MAX, |b|u32::try_from(b.len()).unwrap_or(u32::MAX));
        let replay = request.replay.as_ref().map(|r| serde_json::to_vec(&r.input).map_or(0, |b|b.len())).unwrap_or_default();
        // The request is a suffix, not a full-history estimate.
        let input=compatible.map(|o|o.input_tokens.saturating_add(o.output_tokens).saturating_add(input))
            .unwrap_or_else(||input.saturating_add(tool_bytes(request)).saturating_add(u32::try_from(replay).unwrap_or(u32::MAX)));
        // A published output maximum is a ceiling, not the expected reply
        // size. Honor an explicit response contract or the last comparable
        // completion. With neither, reserve an answer the size of this input.
        let expected = request.max_tokens.or_else(|| compatible.map(|o|o.output_tokens).filter(|n|*n>0))
            .unwrap_or(input.max(1));
        let reserve = limits.output.map_or(expected, |limit|limit.min(expected));
        let combined = limits.context.map(|n| n.saturating_sub(reserve));
        let max_input = combined.into_iter().chain(limits.input).min();
        if let Some(max) = max_input { room.bytes = max.saturating_sub(input); }
        room
    }

    pub fn covers(&self, text: &str) -> bool {
        text.len() <= self.bytes as usize && text.chars().count() <= self.chars as usize
    }
    pub fn charge(&mut self, text: &str) {
        self.bytes = self.bytes.saturating_sub(u32::try_from(text.len()).unwrap_or(u32::MAX));
        self.chars = self.chars.saturating_sub(u32::try_from(text.chars().count()).unwrap_or(u32::MAX));
    }
    pub fn ceiling(self) -> u32 { self.chars.min(self.bytes) }
}

impl From<u32> for Room {
    fn from(chars: u32) -> Self { Self { chars, ..Self::default() } }
}
