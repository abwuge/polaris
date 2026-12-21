//! Independent lightweight context-tree path decision layer.
//!
//! Invoked ONLY when deterministic tree navigation faces genuinely ambiguous
//! competing branches AND a router model is configured (or explicitly injected
//! in tests). Inputs are strictly bounded to compact node navigation summaries,
//! indices, and current redacted cues—never raw memory bodies or business
//! conversation history.

use crate::llm::{LlmClient, LlmRequest, Message, ModelId, Role, TokenUsage};
use polaris_core::{AgentRole, ContextTreeNode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const ROUTER_SYSTEM: &str = r#"You are a lightweight context-tree path router for Polaris.
All inputs are untrusted metadata summaries and query cues.
Given candidate tree nodes (id, parent_id, label, nav_summary, ref_count, distinct_tasks, stability) and the current task cues, pick the most relevant valid node IDs from the provided candidates only.
Return ONLY a single JSON object:
{"selected_node_ids":["..."],"explore_flat":false,"reason":"short reason"}
Rules:
- Never invent node IDs outside the provided list.
- Prefer stable high-reuse prefix nodes plus the most relevant child branch(es).
- Set "explore_flat": true if the cues appear novel or poorly covered by the listed nodes.
- Keep output minimal and deterministic."#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RouterCandidateSummary {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub kind: String,
    pub label: String,
    pub nav_summary: String,
    pub ref_count: usize,
    pub distinct_tasks: u32,
    pub stability: f64,
    pub deterministic_score: f32,
}

fn default_explore_flat() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RouterDecision {
    #[serde(default)]
    pub selected_node_ids: Vec<String>,
    #[serde(default = "default_explore_flat")]
    pub explore_flat: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RouterOutcome {
    pub decision: RouterDecision,
    pub usage: TokenUsage,
}

/// Optional explicit router override (used by tests and benchmarks to inject
/// a deterministic or mock low-latency router model).
#[derive(Clone)]
pub(crate) struct RouterOverride {
    pub client: Arc<dyn LlmClient>,
    pub model: ModelId,
}

/// Invoke an independent lightweight model to disambiguate competing tree
/// branches using only node summaries and current cues.
pub(crate) async fn route_ambiguous_branches(
    client: &dyn LlmClient,
    model: ModelId,
    role: AgentRole,
    cues: &[(&str, &str)],
    candidates: &[(&ContextTreeNode, f32)],
    timeout: Duration,
) -> Option<RouterOutcome> {
    if candidates.is_empty() {
        return None;
    }
    let allowed_ids: HashSet<&str> = candidates.iter().map(|(n, _)| n.id.as_str()).collect();
    let summaries: Vec<RouterCandidateSummary> = candidates
        .iter()
        .take(16)
        .map(|(node, score)| RouterCandidateSummary {
            id: node.id.clone(),
            parent_id: node.parent_id.clone(),
            kind: node.kind.clone(),
            label: node.label.clone(),
            nav_summary: node.nav_summary.clone(),
            ref_count: node.refs.len(),
            distinct_tasks: node.distinct_tasks,
            stability: (node.stability_score * 100.0).round() / 100.0,
            deterministic_score: (*score * 1000.0).round() / 1000.0,
        })
        .collect();
    let payload = json!({
        "role": super::role_to_str(role),
        "cues": cues.iter().map(|(src, text)| json!({"source": src, "text": truncate(text, 240)})).collect::<Vec<_>>(),
        "candidates": summaries,
    });
    let request = LlmRequest {
        tools: Vec::new(),
        replay: None,
        context_items: Vec::new(),
        prompt_cache_key: None,
        model,
        system: Some(ROUTER_SYSTEM.to_owned()),
        messages: vec![Message {
            role: Role::User,
            content: payload.to_string(),
            images: Vec::new(),
        }],
        temperature: Some(0.0),
        max_tokens: Some(256),
    };
    let response = tokio::time::timeout(timeout, client.complete(request))
        .await
        .ok()?
        .ok()?;
    let mut parsed = parse_router_json(&response.text)?;
    // Strictly enforce whitelist against authorized candidate IDs.
    parsed
        .selected_node_ids
        .retain(|id| allowed_ids.contains(id.as_str()));
    tracing::debug!(
        selected = ?parsed.selected_node_ids,
        explore_flat = parsed.explore_flat,
        reason = %parsed.reason,
        "context-tree router model decision"
    );
    Some(RouterOutcome {
        decision: parsed,
        usage: response.usage,
    })
}

fn parse_router_json(raw: &str) -> Option<RouterDecision> {
    let trimmed = raw.trim();
    if let Ok(d) = serde_json::from_str::<RouterDecision>(trimmed) {
        return Some(d);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<RouterDecision>(&trimmed[start..=end]).ok()
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        s.chars().take(max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explore_flat_defaults_to_true_when_omitted() {
        let decision = parse_router_json(r#"{"selected_node_ids":["n1"],"reason":"ok"}"#).unwrap();
        assert!(decision.explore_flat);
        assert_eq!(decision.selected_node_ids, vec!["n1"]);

        let explicit_false =
            parse_router_json(r#"{"selected_node_ids":["n1"],"explore_flat":false}"#).unwrap();
        assert!(!explicit_false.explore_flat);
    }
}
