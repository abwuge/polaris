//! Quality Gate — owns completion authority.
//!
//! Two-phase gate: (1) run every DoD `check` command in the sandbox; if any
//! fail, the task is not done. (2) if all checks pass and there are textual
//! `criteria`, an LLM judges whether they are satisfied given the changed
//! files. Returns a [`QaOutcome`].

use std::sync::Arc;

use polaris_core::{DefinitionOfDone, TaskId};
use serde::Deserialize;

use crate::llm::{LlmClient, LlmError, LlmRequest, Message, ModelId, Role};
use crate::sandbox::{Sandbox, SandboxError};

const QA_SYSTEM: &str = include_str!("../../../prompts/qa.md");

#[derive(Debug, thiserror::Error)]
pub enum QaError {
    #[error("llm error: {0}")]
    Llm(#[from] LlmError),
    #[error("sandbox error: {0}")]
    Sandbox(#[from] SandboxError),
    #[error("could not parse QA JSON: {0}; raw was: {1}")]
    Parse(String, String),
}

pub type Result<T> = std::result::Result<T, QaError>;

#[derive(Debug, Clone)]
pub struct QaOutcome {
    pub passed: bool,
    pub reason: String,
    pub failed_checks: Vec<FailedCheck>,
}

#[derive(Debug, Clone)]
pub struct FailedCheck {
    pub command: String,
    pub exit_code: i32,
    pub tail: String,
}

pub struct QualityGate {
    client: Arc<dyn LlmClient>,
    model: ModelId,
}

impl QualityGate {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self { client, model }
    }

    pub async fn evaluate(
        &self,
        _task_id: TaskId,
        goal_text: &str,
        dod: &DefinitionOfDone,
        sandbox: &Sandbox,
        executor_summary: &str,
    ) -> Result<QaOutcome> {
        // Phase 1: hard checks.
        let mut failed = Vec::new();
        for cmd in &dod.checks {
            let out = sandbox.exec_shell(cmd).await?;
            if out.exit_code != 0 {
                failed.push(FailedCheck {
                    command: cmd.clone(),
                    exit_code: out.exit_code,
                    tail: tail(&out.stderr, 400),
                });
            }
        }
        if !failed.is_empty() {
            let reason = format!(
                "{} of {} DoD check(s) failed",
                failed.len(),
                dod.checks.len()
            );
            return Ok(QaOutcome {
                passed: false,
                reason,
                failed_checks: failed,
            });
        }

        // Phase 2: criteria judge.
        if dod.criteria.is_empty() {
            return Ok(QaOutcome {
                passed: true,
                reason: "all checks passed; no textual criteria".into(),
                failed_checks: vec![],
            });
        }

        let user = build_user(goal_text, dod, executor_summary);
        let response = self
            .client
            .complete(LlmRequest {
                model: self.model.clone(),
                system: Some(QA_SYSTEM.to_string()),
                messages: vec![Message {
                    role: Role::User,
                    content: user,
                }],
                temperature: Some(0.0),
                max_tokens: Some(400),
            })
            .await?;

        let parsed = parse_outcome(&response.text)
            .map_err(|e| QaError::Parse(e, response.text.clone()))?;

        Ok(QaOutcome {
            passed: parsed.passed,
            reason: parsed.reason,
            failed_checks: vec![],
        })
    }
}

fn build_user(goal: &str, dod: &DefinitionOfDone, executor_summary: &str) -> String {
    let crit = dod
        .criteria
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}. {c}", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "## Goal\n{goal}\n\n## DoD criteria\n{crit}\n\n## Executor's summary of what was done\n{executor_summary}\n\n## Output\nReturn strict JSON: {{\"passed\": bool, \"reason\": \"one sentence\"}}.",
    )
}

#[derive(Debug, Deserialize)]
struct ParsedOutcome {
    passed: bool,
    reason: String,
}

fn parse_outcome(text: &str) -> std::result::Result<ParsedOutcome, String> {
    if let Ok(p) = serde_json::from_str::<ParsedOutcome>(text.trim()) {
        return Ok(p);
    }
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{').ok_or("no JSON")?;
    let end = bytes.iter().rposition(|&b| b == b'}').ok_or("no JSON")?;
    if end <= start {
        return Err("malformed braces".into());
    }
    serde_json::from_str(&text[start..=end]).map_err(|e| e.to_string())
}

fn tail(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) && start < s.len() {
        start += 1;
    }
    s[start..].to_string()
}
