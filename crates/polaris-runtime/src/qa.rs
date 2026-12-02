//! Acceptance checks and an evidence-based quality report.

use crate::command;
use crate::llm::{LlmClient, Message, ModelId, Role, TokenUsage};
use crate::roles::{ask_messages, RoleError, RoleResult};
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
    pub workspace_changes: Option<&'a str>,
    pub tool_output: &'a [String],
    pub events: &'a [polaris_core::Event],
}

pub struct QualityGate {
    client: Arc<dyn LlmClient>,
    model: ModelId,
    cache_key: String,
    history: Vec<Message>,
    last_event: polaris_core::EventSeq,
    last_tool_output: Vec<String>,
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
            cache_key: format!("polaris:quality:{}", uuid::Uuid::new_v4()),
            history: Vec::new(),
            last_event: polaris_core::EventSeq::ZERO,
            last_tool_output: Vec::new(),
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
        &mut self,
        task_id: TaskId,
        workspace: &Path,
        evidence: AcceptanceEvidence<'_>,
    ) -> RoleResult<QaOutcome> {
        let dod = evidence.dod;
        let mut failed_checks = Vec::new();
        let mut check_results = Vec::new();
        for cmd in &dod.checks {
            let out = command::run(workspace, cmd)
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
        let new_events: Vec<_> = evidence
            .events
            .iter()
            .filter(|event| event.seq > self.last_event)
            .collect();
        let overlap = (0..=self.last_tool_output.len().min(evidence.tool_output.len()))
            .rev()
            .find(|&count| self.last_tool_output[self.last_tool_output.len() - count..]
                == evidence.tool_output[..count])
            .unwrap_or(0);
        let mut update = serde_json::json!({
            "dod": dod,
            "executor_summary": evidence.proposal,
            "workspace_evidence": evidence.workspace_changes,
            "new_execution_events": new_events,
            "new_tool_output_excerpts": &evidence.tool_output[overlap..],
            "check_results": check_results,
        });
        if self.history.is_empty() {
            update["goal"] = evidence.goal.into();
        }
        self.history.push(Message {
            role: Role::User,
            content: update.to_string(),
        });
        let (parsed, usage): (ParsedOutcome, _) = ask_messages(
            self.client.as_ref(),
            &self.model,
            include_str!("../../../prompts/qa.md"),
            Some(self.cache_key.clone()),
            self.history.clone(),
        )
        .await?;
        self.history.push(Message {
            role: Role::Assistant,
            content: serde_json::to_string(&parsed).expect("review outcome is serializable"),
        });
        if let Some(event) = evidence.events.last() {
            self.last_event = event.seq;
        }
        self.last_tool_output = evidence.tool_output.to_vec();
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

#[derive(Deserialize, Serialize)]
struct ParsedOutcome {
    #[serde(default)]
    criteria: Vec<String>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{LlmError, LlmRequest, LlmResponse};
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
    async fn review_reuses_its_prefix_and_appends_changed_evidence() {
        #[derive(Default)]
        struct Revisions(std::sync::Mutex<Vec<LlmRequest>>);

        #[async_trait::async_trait]
        impl LlmClient for Revisions {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                self.0.lock().unwrap().push(request);
                Ok(LlmResponse {
                    text: r#"{"passed":false,"reason":"Verify the latest delta"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let client = Arc::new(Revisions::default());
        let workspace = tempfile::tempdir().unwrap();
        let mut gate = QualityGate::new(client.clone(), ModelId::new("review"));
        let task = TaskId::new();
        let dod = DefinitionOfDone { criteria: vec![], checks: vec![] };
        for evidence in [vec![String::from("old")], vec!["old".into(), "new".into()]] {
            gate.evaluate(task, workspace.path(), AcceptanceEvidence {
                goal: "Fix layout",
                dod: &dod,
                proposal: evidence.last().unwrap(),
                workspace_changes: None,
                tool_output: &evidence,
                events: &[],
            }).await.unwrap();
        }
        let requests = client.0.lock().unwrap();
        let next_input = requests[1].response_input();
        assert!(next_input.starts_with(&requests[0].response_input()));
        assert_eq!(requests[0].prompt_cache_key, requests[1].prompt_cache_key);
        let update: serde_json::Value =
            serde_json::from_str(&requests[1].messages.last().unwrap().content).unwrap();
        assert_eq!(update["new_tool_output_excerpts"], serde_json::json!(["new"]));
        assert!(update.get("goal").is_none());
    }

    #[tokio::test]
    async fn acceptance_runs_only_explicit_checks() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("package.json"),
            r#"{"packageManager":"pnpm@10.0.0","scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        let mut gate = QualityGate::new(Arc::new(Review), ModelId::new("review"));
        for exit_code in [1, 0] {
            let explicit = DefinitionOfDone {
                criteria: vec![],
                checks: vec![format!("exit {exit_code}")],
            };
            let (outcome, _) = gate
                .evaluate(
                    TaskId::new(),
                    workspace.path(),
                    AcceptanceEvidence {
                        goal: "Fix the regression",
                        dod: &explicit,
                        proposal: "The tests pass",
                        workspace_changes: Some("modified: src/test.ts"),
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
                assert_eq!(outcome.failed_checks[0].command, "exit 1");
            }
        }
    }
}
