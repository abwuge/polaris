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
    pub truncated: bool,
}

pub struct AcceptanceEvidence<'a> {
    pub goal: &'a str,
    pub dod: &'a DefinitionOfDone,
    pub proposal: &'a str,
    pub workspace_diff: &'a str,
    pub events: &'a [polaris_core::Event],
}

pub struct QualityGate {
    client: Arc<dyn LlmClient>,
    model: ModelId,
    memory: Option<Arc<crate::memory::MemoryService>>,
    chat: Option<(
        Arc<crate::Store>,
        polaris_core::AgentId,
        polaris_core::AgentId,
    )>,
}

impl QualityGate {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self {
            client,
            model,
            memory: None,
            chat: None,
        }
    }

    pub fn with_chat(
        mut self,
        store: Arc<crate::Store>,
        quality: polaris_core::AgentId,
        recipient: polaris_core::AgentId,
    ) -> Self {
        self.chat = Some((store, quality, recipient));
        self
    }

    pub fn with_memory(mut self, memory: Arc<crate::memory::MemoryService>) -> Self {
        self.memory = Some(memory);
        self
    }
    pub async fn evaluate(
        &self,
        task_id: TaskId,
        sandbox: &Sandbox,
        evidence: AcceptanceEvidence<'_>,
    ) -> RoleResult<QaOutcome> {
        let dod = evidence.dod;
        let mut failed_checks = Vec::new();
        let mut check_results = Vec::new();
        for cmd in &dod.checks {
            let out = sandbox
                .exec_shell(cmd)
                .await
                .map_err(|e| RoleError::new(e.to_string()))?;
            if let Some(memory) = &self.memory {
                if memory.enabled_for(task_id).await {
                    let _=memory.store.memory_evidence_bounded(task_id,"acceptance_result",&serde_json::json!({"command":cmd,"exit_code":out.exit_code,"stdout":tail(&out.stdout,4000),"stderr":tail(&out.stderr,4000)}).to_string(),out.stdout.len()>4000||out.stderr.len()>4000).await;
                }
            }
            if let Some((store, quality, recipient)) = &self.chat {
                store
                    .role_message(
                        task_id,
                        *quality,
                        vec![*recipient],
                        polaris_core::ChatKind::Tool,
                        format!(
                            "$ {cmd}\n退出码：{}\n\n{}\n{}",
                            out.exit_code,
                            tail(&out.stdout, 4000),
                            tail(&out.stderr, 4000)
                        ),
                        None,
                    )
                    .await
                    .map_err(|e| RoleError::new(e.to_string()))?;
            }
            check_results.push(CheckResult {
                command: cmd.clone(),
                exit_code: out.exit_code,
                stdout: tail(&out.stdout, 4000),
                stderr: tail(&out.stderr, 4000),
                truncated: out.stdout.len() > 4000 || out.stderr.len() > 4000,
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
            serde_json::json!({"goal": evidence.goal, "dod": dod, "executor_summary": evidence.proposal,
                "workspace_evidence": evidence.workspace_diff, "execution_events": evidence.events, "check_results": check_results}),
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
