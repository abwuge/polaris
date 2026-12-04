//! Acceptance checks and an evidence-based quality report.

use crate::command;
use crate::llm::{LlmClient, Message, ModelId, Role, TokenUsage};
use crate::roles::{ask_messages, RoleError, RoleResult};
use polaris_core::{AgentId, Verification, EventSeq, TaskId};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path, sync::Arc};
use tokio::sync::Mutex;

const REVIEW_HISTORY_BYTES: usize = 384_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaOutcome {
    pub passed: bool,
    pub reason: String,
    pub criteria: Vec<String>,
    pub failed_checks: Vec<FailedCheck>,
    pub check_results: Vec<CheckResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedCheck {
    pub command: String,
    pub exit_code: i32,
    pub tail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

pub struct AcceptanceEvidence<'a> {
    pub subject: Option<AgentId>,
    pub goal: &'a str,
    pub dod: &'a Verification,
    pub proposal: &'a str,
    pub workspace_changes: Option<&'a str>,
    pub tool_output: &'a [String],
    pub events: &'a [polaris_core::Event],
}

/// QA can emit evidence without knowing how the memory repository is implemented.
#[async_trait::async_trait]
pub trait EvidenceSink: Send + Sync {
    async fn enabled_for(&self, task: TaskId) -> bool;
    async fn record(&self, task: TaskId, kind: &str, content: &str, truncated: bool)
        -> crate::store::Result<polaris_core::MemoryEvidence>;
}

pub struct QualityGate {
    client: Arc<dyn LlmClient>,
    model: ModelId,
    cache_key: String,
    history: Mutex<ReviewHistory>,
    memory: Option<Arc<dyn EvidenceSink>>,
    chat: Option<(Arc<crate::Store>, AgentId)>,
}

#[derive(Default, Serialize, Deserialize)]
struct ReviewHistory {
    messages: Vec<Message>,
    bytes: usize,
    subject: Option<AgentId>,
    last_event: Option<EventSeq>,
    last_tool_output: Vec<String>,
    goal: String,
    evidence_ids: HashSet<String>,
    last_verdict: Option<(String, QaOutcome)>,
}

impl QualityGate {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self {
            client,
            model,
            cache_key: format!("polaris:quality:{}", uuid::Uuid::new_v4()),
            history: Mutex::default(),
            memory: None,
            chat: None,
        }
    }

    pub fn with_chat(
        mut self,
        store: Arc<crate::Store>,
        quality: AgentId,
    ) -> Self {
        self.chat = Some((store, quality));
        self
    }

    pub fn with_memory(mut self, memory: Arc<dyn EvidenceSink>) -> Self {
        self.memory = Some(memory);
        self
    }
    pub async fn evaluate(
        &self,
        task_id: TaskId,
        workspace: &Path,
        evidence: AcceptanceEvidence<'_>,
    ) -> RoleResult<QaOutcome> {
        self.evaluate_with_checks(task_id, workspace, evidence, &mut Vec::new()).await
    }

    pub(crate) async fn evaluate_with_checks(
        &self,
        task_id: TaskId,
        workspace: &Path,
        evidence: AcceptanceEvidence<'_>,
        check_results: &mut Vec<CheckResult>,
    ) -> RoleResult<QaOutcome> {
        let dod = evidence.dod;
        for cmd in dod.checks.iter().skip(check_results.len()) {
            let out = command::run(workspace, cmd)
                .await
                .map_err(|e| RoleError::new(e.to_string()))?;
            // Record completion before publishing any async telemetry.
            check_results.push(CheckResult {
                command: cmd.clone(),
                exit_code: out.exit_code,
                stdout: tail(&out.stdout, 4000),
                stderr: tail(&out.stderr, 4000),
                truncated: out.stdout.len() > 4000 || out.stderr.len() > 4000,
            });
            if let Some(memory) = &self.memory {
                if memory.enabled_for(task_id).await {
                    let _=memory.record(task_id,"acceptance_result",&serde_json::json!({"command":cmd,"exit_code":out.exit_code,"stdout":tail(&out.stdout,4000),"stderr":tail(&out.stderr,4000)}).to_string(),out.stdout.len()>4000||out.stderr.len()>4000).await;
                }
            }
            if let (Some((store, quality)), Some(recipient)) = (&self.chat, evidence.subject) {
                store
                    .role_message(
                        task_id,
                        *quality,
                        vec![recipient],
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
        }
        let failed_checks: Vec<_> = check_results.iter().filter(|check| check.exit_code != 0)
            .map(|check| FailedCheck {
                command: check.command.clone(),
                exit_code: check.exit_code,
                tail: tail(&format!("{}\n{}", check.stdout, check.stderr), 4000),
            }).collect();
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
                    check_results: check_results.clone(),
                },
                TokenUsage::default(),
            ));
        }
        // Checks can run concurrently. Only model requests share the review timeline.
        let mut history = self.history.lock().await;
        let subject = evidence.subject.map_or_else(|| "none".into(), |id| id.to_string());
        let stream = format!("review:{subject}");
        let cache_key = if let Some((store, quality)) = &self.chat {
            *history = store.context_state(task_id, *quality, &stream).await
                .map_err(|error| RoleError::new(error.to_string()))?.unwrap_or_default();
            format!("polaris:quality:{quality}:{subject}")
        } else { self.cache_key.clone() };
        let evidence_signature = crate::util::hash(&serde_json::json!({
            "subject":evidence.subject, "goal":evidence.goal, "dod":dod,
            "proposal":evidence.proposal, "workspace":evidence.workspace_changes,
            "output":evidence.tool_output, "events":evidence.events, "checks":check_results,
        }).to_string());
        if self.chat.is_some() {
            if let Some((signature, verdict)) = &history.last_verdict {
                if signature == &evidence_signature {
                    return Ok((verdict.clone(), TokenUsage::default()));
                }
            }
        }
        let checks: Vec<_> = check_results.iter().map(|check| {
            let mut value = serde_json::to_value(check).expect("check result is serializable");
            let payload = value.to_string();
            let id = format!("check:{}", crate::util::hash(&payload));
            value["evidence_id"] = id.clone().into();
            (id, value, payload.len())
        }).collect();
        let outputs: Vec<_> = evidence.tool_output.iter().map(|output| {
            let id = format!("output:{}", crate::util::hash(output));
            (id.clone(), serde_json::json!({"evidence_id": id, "excerpt": output}), output.len())
        }).collect();
        // A different execution subject has a different authorization scope.
        // Never retain another role's full review history just for caching.
        if history.bytes >= REVIEW_HISTORY_BYTES || history.subject != evidence.subject
        {
            *history = ReviewHistory::default();
        }
        let new_subject = history.messages.is_empty() || history.subject != evidence.subject;
        let last_event = if new_subject { None } else { history.last_event };
        let new_events: Vec<_> = evidence
            .events
            .iter()
            .filter(|event| last_event.is_none_or(|last_seq| event.seq > last_seq))
            .collect();
        let previous_output = if new_subject { &[][..] } else { &history.last_tool_output };
        let overlap = (0..=previous_output.len().min(evidence.tool_output.len()))
            .rev()
            .find(|&count| previous_output[previous_output.len() - count..]
                == evidence.tool_output[..count])
            .unwrap_or(0);
        let encode = |(id, value, _): &(String, serde_json::Value, usize)| {
            if history.evidence_ids.contains(id) {
                serde_json::json!({"evidence_id": id})
            } else {
                value.clone()
            }
        };
        let mut update = serde_json::json!({
            "review_subject": evidence.subject,
            "new_review_subject": new_subject,
            "dod": dod,
            "executor_summary": evidence.proposal,
            "workspace_evidence": evidence.workspace_changes,
            "new_execution_events": new_events,
            "new_tool_output_excerpts": outputs[overlap..].iter().map(encode).collect::<Vec<_>>(),
            "check_results": checks.iter().map(encode).collect::<Vec<_>>(),
        });
        if new_subject || history.goal != evidence.goal {
            update["goal"] = evidence.goal.into();
        }
        let submission = Message {
            role: Role::User,
            images: Vec::new(),
            content: update.to_string(),
        };
        let mut messages = history.messages.clone();
        messages.push(submission.clone());
        let (parsed, usage): (ParsedOutcome, _) = ask_messages(
            self.client.as_ref(),
            &self.model,
            include_str!("../../../prompts/qa.md"),
            Some(cache_key),
            messages,
        )
        .await?;
        let verdict = Message {
            role: Role::Assistant,
            images: Vec::new(),
            content: serde_json::to_string(&parsed).expect("review outcome is serializable"),
        };
        history.bytes += submission.content.len() + verdict.content.len();
        history.messages.extend([submission, verdict]);
        history.subject = evidence.subject;
        history.goal = evidence.goal.to_owned();
        history.last_event = evidence.events.last().map(|event| event.seq).or(last_event);
        history.last_tool_output = evidence.tool_output.to_vec();
        history.evidence_ids.extend(checks.into_iter().chain(outputs).map(|(id, _, _)| id));
        let outcome = QaOutcome {
            passed: parsed.passed,
            reason: parsed.reason,
            criteria: if dod.criteria.is_empty() { parsed.criteria } else { dod.criteria.clone() },
            failed_checks,
            check_results: check_results.clone(),
        };
        history.last_verdict = Some((evidence_signature, outcome.clone()));
        if let Some((store, quality)) = &self.chat {
            store.put_context_state(task_id, *quality, &stream, &*history).await
                .map_err(|error| RoleError::new(error.to_string()))?;
        }
        Ok((outcome, usage))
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
            Ok(LlmResponse { replay: None,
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
                Ok(LlmResponse { replay: None,
                    text: r#"{"passed":false,"reason":"Verify the latest delta"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let client = Arc::new(Revisions::default());
        let workspace = tempfile::tempdir().unwrap();
        let gate = QualityGate::new(client.clone(), ModelId::new("review"));
        let task = TaskId::new();
        let dod = Verification { criteria: vec![], checks: vec![] };
        let first = AgentId::new();
        let second = AgentId::new();
        let shared = "common check output and observations. ".repeat(120);
        for (subject, goal, evidence) in [
            (first, "Fix layout", vec![shared.clone()]),
            (first, "Fix layout", vec![shared.clone(), "new".into()]),
            (second, "Verify integration", vec![shared, "integrated".into()]),
        ] {
            gate.evaluate(task, workspace.path(), AcceptanceEvidence {
                subject: Some(subject),
                goal,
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
        assert_eq!(update["new_tool_output_excerpts"][0]["excerpt"], "new");
        assert_eq!(update["new_tool_output_excerpts"].as_array().unwrap().len(), 1);
        assert!(update.get("goal").is_none());

        assert!(!requests[2].response_input().starts_with(&next_input));
        assert_eq!(requests[2].messages.len(), 1);
        let independent: serde_json::Value =
            serde_json::from_str(&requests[2].messages.last().unwrap().content).unwrap();
        assert_eq!(independent["new_review_subject"], true);
        assert_eq!(independent["goal"], "Verify integration");
        let original: serde_json::Value =
            serde_json::from_str(&requests[0].messages[0].content).unwrap();
        assert_eq!(
            independent["new_tool_output_excerpts"][0],
            original["new_tool_output_excerpts"][0]
        );
        assert_eq!(independent["new_tool_output_excerpts"][1]["excerpt"], "integrated");
    }

    #[tokio::test]
    async fn acceptance_runs_only_explicit_checks() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("package.json"),
            r#"{"packageManager":"pnpm@10.0.0","scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        let gate = QualityGate::new(Arc::new(Review), ModelId::new("review"));
        for exit_code in [1, 0] {
            let explicit = Verification {
                criteria: vec![],
                checks: vec![format!("exit {exit_code}")],
            };
            let (outcome, _) = gate
                .evaluate(
                    TaskId::new(),
                    workspace.path(),
                    AcceptanceEvidence {
                        subject: None,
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
