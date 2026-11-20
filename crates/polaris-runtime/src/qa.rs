//! Acceptance checks and an evidence-based quality report.

use crate::llm::{LlmClient, ModelId, TokenUsage};
use crate::roles::{ask, RoleError, RoleResult};
use crate::sandbox::Sandbox;
use polaris_core::{DefinitionOfDone, TaskId};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};

#[derive(Debug, Clone, Serialize)]
pub struct QaOutcome {
    pub passed: bool,
    pub reason: String,
    pub criteria: Vec<String>,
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
    pub workspace_diff: Option<&'a str>,
    pub tool_output: &'a [String],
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
        let checks = if dod.checks.is_empty() && evidence.workspace_diff.is_some() {
            project_checks(sandbox.workspace())
        } else {
            dod.checks.clone()
        };
        let mut failed_checks = Vec::new();
        let mut check_results = Vec::new();
        for cmd in &checks {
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
                    reason: failed_checks
                        .iter()
                        .map(|check| {
                            format!(
                                "`{}` 退出码 {}\n命令输出（仅作证据）\n{:?}",
                                check.command,
                                check.exit_code,
                                check.tail.trim()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                    criteria: dod.criteria.clone(),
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
                "workspace_evidence": evidence.workspace_diff, "execution_events": evidence.events, "recent_tool_output_excerpts": evidence.tool_output, "check_results": check_results}),
        )
        .await?;
        Ok((
            QaOutcome {
                passed: parsed.passed,
                reason: parsed.reason,
                criteria: if dod.criteria.is_empty() {
                    parsed.criteria
                } else {
                    dod.criteria.clone()
                },
                failed_checks,
                check_results,
            },
            usage,
        ))
    }
}

#[derive(Deserialize)]
struct ParsedOutcome {
    #[serde(default)]
    criteria: Vec<String>,
    passed: bool,
    reason: String,
}

fn project_checks(workspace: &Path) -> Vec<String> {
    let mut checks = Vec::new();
    if workspace.join("Cargo.toml").is_file() {
        checks.push("cargo test --workspace".into());
    }

    if let Some(package) = std::fs::read_to_string(workspace.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    {
        let configured = package["packageManager"]
            .as_str()
            .and_then(|s| s.split_once('@'))
            .map(|(name, _)| name);
        let runner = match configured {
            Some("pnpm") => "pnpm",
            Some("yarn") => "yarn",
            Some("bun") => "bun",
            Some("npm") => "npm",
            _ if workspace.join("pnpm-lock.yaml").is_file() => "pnpm",
            _ if workspace.join("yarn.lock").is_file() => "yarn",
            _ if workspace.join("bun.lock").is_file() || workspace.join("bun.lockb").is_file() => {
                "bun"
            }
            _ => "npm",
        };
        for script in ["check", "test"] {
            if package["scripts"][script].as_str().is_some_and(|command| {
                !command.trim().is_empty() && !command.contains("Error: no test specified")
            }) {
                checks.push(format!("CI=1 {runner} run {script}"));
            }
        }
    }

    if workspace.join("pytest.ini").is_file()
        || std::fs::read_to_string(workspace.join("pyproject.toml")).is_ok_and(|text| {
            text.lines()
                .any(|line| line.trim() == "[tool.pytest.ini_options]")
        })
    {
        checks.push("python3 -m pytest".into());
    }
    checks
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{LlmError, LlmRequest, LlmResponse};
    use crate::sandbox::{CommandRunner, ExecOutput, SandboxConfig};

    struct TestRunner(i32);

    #[async_trait::async_trait]
    impl CommandRunner for TestRunner {
        async fn run(&self, _: &Path, command: &str) -> crate::sandbox::Result<ExecOutput> {
            assert_eq!(command, "CI=1 pnpm run test");
            Ok(ExecOutput {
                exit_code: self.0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    struct Review;

    #[async_trait::async_trait]
    impl LlmClient for Review {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let input: serde_json::Value =
                serde_json::from_str(&request.messages[0].content).unwrap();
            assert_eq!(input["check_results"][0]["exit_code"], 0);
            Ok(LlmResponse {
                text: r#"{"passed":true,"criteria":["Existing tests pass"],"reason":"Verified"}"#
                    .into(),
                usage: TokenUsage::default(),
            })
        }
    }

    #[tokio::test]
    async fn acceptance_runs_discovered_checks_without_user_input() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("package.json"),
            r#"{"packageManager":"pnpm@10.0.0","scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        let gate = QualityGate::new(Arc::new(Review), ModelId::new("review"));
        let explicit = DefinitionOfDone {
            criteria: vec![],
            checks: vec![],
        };
        for exit_code in [1, 0] {
            let sandbox = Sandbox::new(SandboxConfig::new(
                workspace.path().to_owned(),
                Arc::new(TestRunner(exit_code)),
            ));
            let (outcome, _) = gate
                .evaluate(
                    TaskId::new(),
                    &sandbox,
                    AcceptanceEvidence {
                        goal: "Fix the regression",
                        dod: &explicit,
                        proposal: "The tests pass",
                        workspace_diff: Some("Changed files: src/test.ts"),
                        tool_output: &[],
                        events: &[],
                    },
                )
                .await
                .unwrap();
            assert_eq!(outcome.passed, exit_code == 0);
            assert_eq!(outcome.check_results[0].exit_code, exit_code);
            if outcome.passed {
                assert_eq!(outcome.criteria, ["Existing tests pass"]);
            } else {
                assert_eq!(outcome.failed_checks[0].command, "CI=1 pnpm run test");
            }
        }
    }
}
