//! Acceptance checks and an evidence-based quality report.

use crate::llm::{LlmClient, ModelId, TokenUsage};
use crate::roles::{ask, RoleError, RoleResult};
use crate::sandbox::Sandbox;
use polaris_core::{DefinitionOfDone, TaskId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct QaOutcome {
    pub passed: bool,
    pub reason: String,
    pub failed_checks: Vec<FailedCheck>,
    pub check_results: Vec<CheckResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailedCheck {
    pub command: String,
    pub exit_code: i32,
    pub tail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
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
        workspace_evidence: &str,
    ) -> RoleResult<QaOutcome> {
        let mut failed_checks = Vec::new();
        let mut check_results = Vec::new();
        for cmd in &dod.checks {
            let out = sandbox
                .exec_shell(cmd)
                .await
                .map_err(|e| RoleError::new(e.to_string()))?;
            check_results.push(CheckResult {
                command: cmd.clone(),
                exit_code: out.exit_code,
                stdout: tail(&out.stdout, 4000),
                stderr: tail(&out.stderr, 4000),
            });
            if out.exit_code != 0 {
                failed_checks.push(FailedCheck {
                    command: cmd.clone(),
                    exit_code: out.exit_code,
                    tail: tail(&format!("{}\n{}", out.stdout, out.stderr), 4000),
                });
            }
        }
        if !failed_checks.is_empty() {
            return Ok((
                QaOutcome {
                    passed: false,
                    reason: format!(
                        "{} of {} acceptance check(s) failed",
                        failed_checks.len(),
                        dod.checks.len()
                    ),
                    failed_checks,
                    check_results,
                },
                TokenUsage::default(),
            ));
        }
        let (parsed, usage): (ParsedOutcome, _) = ask(
            self.client.as_ref(),
            &self.model,
            include_str!("../../../prompts/qa.md"),
            serde_json::json!({"goal": goal_text, "dod": dod, "executor_summary": executor_summary,
                "workspace_evidence": workspace_evidence, "check_results": check_results}),
        )
        .await?;
        Ok((
            QaOutcome {
                passed: parsed.passed,
                reason: parsed.reason,
                failed_checks,
                check_results,
            },
            usage,
        ))
    }
}

#[derive(Deserialize)]
struct ParsedOutcome {
    passed: bool,
    reason: String,
}

fn tail(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_owned();
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}
