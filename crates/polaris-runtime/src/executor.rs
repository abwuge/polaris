//! Executor — LLM-driven coding agent.
//!
//! Each step the Executor produces one ExecutorStep (read / edit / run /
//! report / done) which the runtime applies via the sandbox. The step is
//! also serialised as a Telemetry-compatible JSON line so the same parser
//! handles both real Executor output and synthetic test streams.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::llm::{LlmClient, LlmError, LlmRequest, Message, ModelId, Role, TokenUsage};
use crate::sandbox::{ExecOutput, Sandbox, SandboxError};

const EXECUTOR_SYSTEM: &str = include_str!("../../../prompts/executor.md");

#[derive(Debug, thiserror::Error)]
pub enum ExecutorError {
    #[error("llm error: {0}")]
    Llm(#[from] LlmError),
    #[error("sandbox error: {0}")]
    Sandbox(#[from] SandboxError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not parse executor step: {0}; raw was: {1}")]
    Parse(String, String),
}

pub type Result<T> = std::result::Result<T, ExecutorError>;

/// One unit of Executor work, decided by the LLM. Mirrors the JSON shape
/// emitted on stdout for Telemetry consumption.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum ExecutorStep {
    Read {
        file: String,
        intent: String,
    },
    Edit {
        file: String,
        contents: String,
        intent: String,
    },
    Run {
        command: String,
        intent: String,
    },
    /// Self-report — advisory only.
    Report {
        current_action: String,
        completed: Vec<String>,
        self_assessment: String,
    },
    /// Executor declares it has completed (DoD passes are decided by QA).
    Done {
        summary: String,
    },
}

pub struct Executor {
    client: Arc<dyn LlmClient>,
    model: ModelId,
    sandbox: Sandbox,
    /// History of (step, observation) pairs given back to the LLM.
    history: Vec<HistoryEntry>,
    /// Latest correction / reminder injected from the Supervisor.
    pending_intervention: Option<String>,
    goal_text: String,
    dod: Vec<String>,
    /// Token usage accumulated since `take_usage` was last called.
    pending_usage: TokenUsage,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    step: ExecutorStep,
    observation: String,
    truncated: bool,
}

impl Executor {
    pub fn new(
        client: Arc<dyn LlmClient>,
        model: ModelId,
        sandbox: Sandbox,
        goal_text: String,
        dod: Vec<String>,
    ) -> Self {
        Self {
            client,
            model,
            sandbox,
            history: Vec::new(),
            pending_intervention: None,
            goal_text,
            dod,
            pending_usage: TokenUsage::default(),
        }
    }

    pub fn workspace(&self) -> PathBuf {
        self.sandbox.workspace().to_path_buf()
    }

    /// Drains accumulated token usage. Caller is expected to add this to the
    /// orchestrator-level budget on every step.
    pub fn take_usage(&mut self) -> TokenUsage {
        std::mem::take(&mut self.pending_usage)
    }

    /// Inject a Supervisor-issued correction into the next prompt.
    pub fn inject_intervention(&mut self, instruction: String) {
        self.pending_intervention = Some(instruction);
    }

    /// Decide and execute one step. Returns:
    /// - `Some(line)` — the Telemetry-compatible JSON line to append to the
    ///   event stream
    /// - `None` — no work to do (e.g. Done was reached on a previous step
    ///   and the caller hasn't picked it up yet)
    pub async fn step(&mut self) -> Result<String> {
        let request = LlmRequest {
            model: self.model.clone(),
            system: Some(EXECUTOR_SYSTEM.to_string()),
            messages: vec![Message {
                role: Role::User,
                content: self.build_user_prompt(),
            }],
            temperature: None,
            max_tokens: Some(8192),
        };

        let response = self.client.complete(request).await?;
        self.pending_usage.input_tokens = self
            .pending_usage
            .input_tokens
            .saturating_add(response.usage.input_tokens);
        self.pending_usage.output_tokens = self
            .pending_usage
            .output_tokens
            .saturating_add(response.usage.output_tokens);
        self.pending_intervention = None;

        let step = parse_step(&response.text)
            .map_err(|e| ExecutorError::Parse(e, response.text.clone()))?;

        let (observation, telemetry_line, truncated) = self.apply_step(&step).await?;
        self.history.push(HistoryEntry {
            step,
            observation,
            truncated,
        });
        Ok(telemetry_line)
    }

    pub fn latest_evidence(&self) -> Option<(String, bool)> {
        let h = self.history.last()?;
        if !matches!(
            h.step,
            ExecutorStep::Read { .. } | ExecutorStep::Edit { .. } | ExecutorStep::Run { .. }
        ) {
            return None;
        }
        Some((
            serde_json::json!({"step": h.step, "observation": h.observation}).to_string(),
            h.truncated,
        ))
    }

    fn build_user_prompt(&self) -> String {
        let mut s = String::new();
        s.push_str("## Goal\n");
        s.push_str(&self.goal_text);
        s.push_str("\n\n## Definition of Done\n");
        if self.dod.is_empty() {
            s.push_str("(none specified)\n");
        } else {
            for (i, c) in self.dod.iter().enumerate() {
                s.push_str(&format!("{}. {c}\n", i + 1));
            }
        }
        if let Some(int) = &self.pending_intervention {
            s.push_str("\n## Supervisor intervention (act on this NOW)\n");
            s.push_str(int);
            s.push('\n');
        }
        s.push_str("\n## History\n");
        if self.history.is_empty() {
            s.push_str("(empty — first step)\n");
        } else {
            for (i, h) in self.history.iter().enumerate() {
                let step_json = serde_json::to_string(&h.step).unwrap_or_default();
                s.push_str(&format!(
                    "step {}: {}\nobservation: {}\n\n",
                    i + 1,
                    step_json,
                    truncate(&h.observation, 800)
                ));
            }
        }
        s.push_str(
            "\n## Output\nReturn the strict JSON for the next single step (see system prompt).",
        );
        s
    }

    async fn apply_step(&self, step: &ExecutorStep) -> Result<(String, String, bool)> {
        match step {
            ExecutorStep::Read { file, intent } => {
                let path = self.sandbox.workspace().join(file);
                let contents = match tokio::fs::read_to_string(&path).await {
                    Ok(s) => s,
                    Err(e) => format!("(read failed: {e})"),
                };
                let line = serde_json::json!({
                    "type": "tool",
                    "tool": "read",
                    "file": file,
                    "intent": intent,
                })
                .to_string();
                Ok((
                    truncate(&contents, 16000).to_string(),
                    line,
                    contents.len() > 16000,
                ))
            }
            ExecutorStep::Edit {
                file,
                contents,
                intent,
            } => {
                let path = self.sandbox.workspace().join(file);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await.ok();
                }
                let prev_lines = match tokio::fs::read_to_string(&path).await {
                    Ok(s) => s.lines().count() as i64,
                    Err(_) => 0,
                };
                tokio::fs::write(&path, contents).await?;
                let new_lines = contents.lines().count() as i64;
                let lines_changed = (new_lines - prev_lines).unsigned_abs() as u32;
                let lines_changed = lines_changed.max(1); // any write counts
                let line = serde_json::json!({
                    "type": "tool",
                    "tool": "edit",
                    "file": file,
                    "lines_changed": lines_changed,
                    "intent": intent,
                })
                .to_string();
                Ok((
                    format!("wrote {} bytes to {file}", contents.len()),
                    line,
                    false,
                ))
            }
            ExecutorStep::Run { command, intent } => {
                let output = self.sandbox.exec_shell(command).await?;
                let line = serde_json::json!({
                    "type": "tool",
                    "tool": "run",
                    "command": command,
                    "exit_code": output.exit_code,
                    "error": err_summary(&output),
                    "intent": intent,
                })
                .to_string();
                let observation = format!(
                    "exit={} stdout={} stderr={}",
                    output.exit_code,
                    truncate(&output.stdout, 8000),
                    truncate(&output.stderr, 8000)
                );
                Ok((
                    observation,
                    line,
                    output.stdout.len() > 8000 || output.stderr.len() > 8000,
                ))
            }
            ExecutorStep::Report {
                current_action,
                completed,
                self_assessment,
            } => {
                let line = serde_json::json!({
                    "type": "report",
                    "step": self.history.len() as u64 + 1,
                    "current_action": current_action,
                    "completed": completed,
                    "self_assessment": self_assessment,
                })
                .to_string();
                Ok(("(reported)".into(), line, false))
            }
            ExecutorStep::Done { summary } => {
                let line = serde_json::json!({
                    "type": "exit",
                    "exit_code": 0,
                    "reason": format!("executor done: {summary}"),
                })
                .to_string();
                Ok((format!("done: {summary}"), line, false))
            }
        }
    }
}

fn err_summary(o: &ExecOutput) -> Option<String> {
    if o.exit_code == 0 {
        None
    } else {
        Some(truncate(o.stderr.trim(), 200).to_string())
    }
}

fn parse_step(text: &str) -> std::result::Result<ExecutorStep, String> {
    if let Ok(s) = serde_json::from_str::<ExecutorStep>(text.trim()) {
        return Ok(s);
    }
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{').ok_or("no JSON")?;
    let end = bytes.iter().rposition(|&b| b == b'}').ok_or("no JSON")?;
    if end <= start {
        return Err("malformed braces".into());
    }
    serde_json::from_str(&text[start..=end]).map_err(|e| e.to_string())
}

fn truncate(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut end = n;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_step_handles_pure_json() {
        let s = parse_step(r#"{"step":"done","summary":"ok"}"#).unwrap();
        assert!(matches!(s, ExecutorStep::Done { .. }));
    }

    #[test]
    fn parse_step_extracts_from_prose() {
        let s = parse_step(
            "Sure, here is the next step:\n```json\n{\"step\":\"done\",\"summary\":\"ok\"}\n```\nThanks!",
        )
        .unwrap();
        assert!(matches!(s, ExecutorStep::Done { .. }));
    }
}
