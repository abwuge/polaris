//! Supervisor cycle — v0.1 merged Analyzer + Judge + Corrector.
//!
//! Loads the prompt template from disk, builds the LLM request from the
//! current Goal + recent Events, parses a strict-JSON Decision out of the
//! response. One LLM call per cycle.

use std::path::PathBuf;
use std::sync::Arc;

use polaris_core::{
    Decision, DecisionId, DeviationLevel, Event, EventKind, EventSeq, Goal, InterventionLevel,
    TaskId,
};
use serde::Deserialize;

use crate::llm::{LlmClient, LlmError, LlmRequest, Message, ModelId, Role, TokenUsage};

/// Bundled prompt — used when no override path is configured.
const DEFAULT_PROMPT: &str = include_str!("../../../prompts/supervisor.md");

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("llm error: {0}")]
    Llm(#[from] LlmError),
    #[error("could not parse supervisor JSON output: {0}; raw was: {1}")]
    Parse(String, String),
    #[error("prompt template missing required front matter")]
    InvalidTemplate,
}

pub type Result<T> = std::result::Result<T, SupervisorError>;

pub struct Supervisor {
    client: Arc<dyn LlmClient>,
    /// Optional path to an external prompt template. When `None` (or the file
    /// doesn't exist), the bundled prompt is used.
    template_path: Option<PathBuf>,
    model: ModelId,
    max_recent_events: usize,
}

impl Supervisor {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self {
            client,
            template_path: None,
            model,
            max_recent_events: 30,
        }
    }

    pub fn with_template_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.template_path = Some(path.into());
        self
    }

    pub fn with_max_recent_events(mut self, n: usize) -> Self {
        self.max_recent_events = n;
        self
    }

    /// Run one supervision cycle. Returns the [`Decision`] anchored to
    /// `applies_at` (the latest event seq the supervisor saw) and the
    /// token usage of this cycle.
    pub async fn evaluate(
        &self,
        task_id: TaskId,
        goal: &Goal,
        recent: &[Event],
        last_decision: Option<&Decision>,
    ) -> Result<(Decision, TokenUsage)> {
        let template = self.load_template()?;
        let applies_at = recent
            .last()
            .map(|e| e.seq)
            .unwrap_or(EventSeq::ZERO);

        let user_msg = build_user_payload(goal, recent, last_decision, self.max_recent_events);

        let request = LlmRequest {
            model: self.model.clone(),
            system: Some(template),
            messages: vec![Message {
                role: Role::User,
                content: user_msg,
            }],
            temperature: Some(0.1),
            max_tokens: Some(800),
        };

        let response = self.client.complete(request).await?;
        let usage = response.usage;
        let parsed = parse_decision(&response.text)
            .map_err(|e| SupervisorError::Parse(e, response.text.clone()))?;

        Ok((
            Decision {
                id: DecisionId::new(),
                task_id,
                applies_at,
                deviation: parsed.deviation,
                level: parsed.level,
                rationale: parsed.rationale,
                instruction: parsed.instruction,
                confidence: parsed.confidence,
            },
            usage,
        ))
    }

    fn load_template(&self) -> Result<String> {
        let raw = match &self.template_path {
            Some(p) if p.exists() => std::fs::read_to_string(p)?,
            _ => DEFAULT_PROMPT.to_string(),
        };
        let stripped = strip_front_matter(&raw).ok_or(SupervisorError::InvalidTemplate)?;
        Ok(stripped.trim().to_string())
    }
}

fn strip_front_matter(s: &str) -> Option<&str> {
    if let Some(rest) = s.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let after = &rest[end + 4..];
            return Some(after.trim_start_matches('\n'));
        }
        return None;
    }
    Some(s)
}

fn build_user_payload(
    goal: &Goal,
    events: &[Event],
    last_decision: Option<&Decision>,
    cap: usize,
) -> String {
    let trimmed: Vec<&Event> = events.iter().rev().take(cap).collect();
    let trimmed: Vec<&Event> = trimmed.into_iter().rev().collect();

    let events_json = serde_json::to_string_pretty(&trimmed.iter().map(event_summary).collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".to_string());
    let dod_text = goal
        .dod
        .criteria
        .iter()
        .enumerate()
        .map(|(i, c)| format!("  {}. {c}", i + 1))
        .collect::<Vec<_>>()
        .join("\n");

    let last = match last_decision {
        Some(d) => format!(
            "Previous decision @seq={}: level={:?}, deviation={:?}, confidence={:.2}\nRationale: {}",
            d.applies_at.0, d.level, d.deviation, d.confidence, d.rationale
        ),
        None => "No previous decision.".to_string(),
    };

    format!(
        "## Goal\n{goal}\n\n## Definition of Done\n{dod}\n\n## Last decision\n{last}\n\n## Recent events ({n})\n{events}\n\n## Output\nReturn the strict JSON described in the system prompt.",
        goal = goal.text,
        dod = if dod_text.is_empty() { "  (none specified)".into() } else { dod_text },
        last = last,
        n = trimmed.len(),
        events = events_json,
    )
}

fn event_summary(e: &&Event) -> serde_json::Value {
    serde_json::json!({
        "seq": e.seq.0,
        "kind": &e.kind,
        "intent": &e.executor_intent,
    })
}

#[derive(Debug, Deserialize)]
struct ParsedDecision {
    deviation: DeviationLevel,
    level: InterventionLevel,
    rationale: String,
    #[serde(default)]
    instruction: Option<String>,
    confidence: f32,
}

fn parse_decision(text: &str) -> std::result::Result<ParsedDecision, String> {
    // Try the whole body first; if that fails, scan for the first {...} block.
    if let Ok(p) = serde_json::from_str::<ParsedDecision>(text.trim()) {
        return Ok(p);
    }
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{').ok_or("no JSON object")?;
    let end = bytes
        .iter()
        .rposition(|&b| b == b'}')
        .ok_or("no JSON object")?;
    if end <= start {
        return Err("malformed object braces".into());
    }
    let slice = &text[start..=end];
    serde_json::from_str(slice).map_err(|e| e.to_string())
}

// Keep a permissive view of EventKind in the prompt: the JSON gets serialised
// via the existing serde tags, so the LLM sees a tagged union directly.
#[allow(dead_code)]
fn _typecheck_event_kind(_: EventKind) {}
