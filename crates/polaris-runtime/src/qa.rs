//! Optional independent semantic reviewer. It never runs check commands.

use crate::verification::{CheckResult, VerificationOutcome, deterministic_outcome};
use crate::llm::{LlmClient, Message, ModelId, Role, TokenUsage};
use crate::roles::{ask_messages, RoleError, RoleResult};
use polaris_core::{AgentId, Verification, EventSeq, TaskId};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};
use tokio::sync::Mutex;

const REVIEW_HISTORY_BYTES: usize = 384_000;

pub struct AcceptanceEvidence<'a> {
    pub subject: Option<AgentId>,
    pub goal: &'a str,
    pub dod: &'a Verification,
    pub proposal: &'a str,
    pub workspace_changes: Option<&'a str>,
    pub tool_output: &'a [String],
    pub events: &'a [polaris_core::Event],
}

pub struct QualityGate {
    client: Arc<dyn LlmClient>,
    model: ModelId,
    cache_key: String,
    history: Mutex<ReviewHistory>,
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
    last_verdict: Option<(String, VerificationOutcome)>,
}

impl QualityGate {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self {
            client,
            model,
            cache_key: format!("polaris:quality:{}", uuid::Uuid::new_v4()),
            history: Mutex::default(),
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

    pub async fn evaluate(
        &self,
        task_id: TaskId,
        evidence: AcceptanceEvidence<'_>,
        check_results: &[CheckResult],
    ) -> RoleResult<VerificationOutcome> {
        let dod = evidence.dod;
        let deterministic = deterministic_outcome(dod, check_results);
        if !deterministic.missing_checks.is_empty() {
            return Err(RoleError::new("semantic review requires current deterministic checks"));
        }
        if !deterministic.passed {
            return Ok((deterministic, TokenUsage::default()));
        }
        // Only semantic model requests share the review timeline.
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
        let outcome = VerificationOutcome {
            passed: parsed.passed,
            independent_reviewed: true,
            missing_checks: Vec::new(),
            reason: parsed.reason,
            criteria: if dod.criteria.is_empty() { parsed.criteria } else { dod.criteria.clone() },
            failed_checks: Vec::new(),
            check_results: check_results.to_vec(),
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
            gate.evaluate(task, AcceptanceEvidence {
                subject: Some(subject),
                goal,
                dod: &dod,
                proposal: evidence.last().unwrap(),
                workspace_changes: None,
                tool_output: &evidence,
                events: &[],
            }, &[]).await.unwrap();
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
    async fn semantic_review_consumes_only_actual_check_receipts() {
        let gate = QualityGate::new(Arc::new(Review), ModelId::new("review"));
        let explicit = Verification { criteria: vec![], checks: vec!["test".into()] };
        let evidence = || AcceptanceEvidence {
            subject: None, goal: "Fix the regression", dod: &explicit,
            proposal: "The tests pass", workspace_changes: Some("modified: src/test.ts"),
            tool_output: &[], events: &[],
        };
        assert!(gate.evaluate(TaskId::new(), evidence(), &[]).await.is_err());
        for exit_code in [1, 0] {
            let check = CheckResult {
                command: "test".into(), exit_code, stdout: "".into(),
                stderr: "".into(), truncated: false,
            };
            let (outcome, _) = gate.evaluate(TaskId::new(), evidence(), &[check]).await.unwrap();
            assert_eq!(outcome.passed, exit_code == 0);
            assert_eq!(outcome.check_results[0].exit_code, exit_code);
            if outcome.passed { assert_eq!(outcome.criteria, ["Existing tests pass"]); }
            else { assert_eq!(outcome.failed_checks[0].command, "test"); }
        }
    }
}
