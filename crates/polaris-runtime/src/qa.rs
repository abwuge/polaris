//! Optional independent semantic reviewer. It never runs check commands.

use crate::verification::{CheckResult, VerificationOutcome, deterministic_outcome};
use crate::llm::{LlmClient, LlmError, Message, ModelId, Role, TokenUsage};
use crate::roles::{message_request, parse_response, RoleError, RoleResult};
use polaris_core::{AgentId, Verification, EventSeq, TaskId};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path, sync::Arc};
use tokio::sync::Mutex;

pub struct AcceptanceEvidence<'a> {
    pub subject: Option<AgentId>,
    pub goal: &'a str,
    pub dod: &'a Verification,
    pub proposal: &'a str,
    pub workspace_changes: Option<&'a str>,
    pub tool_output: &'a [String],
    pub events: &'a [polaris_core::Event],
}

pub(crate) struct ReviewContext<'a> {
    pub workspace: &'a Path,
    pub task_tokens_left: Option<u64>,
    pub information_need: &'a str,
    pub accepted: Option<&'a polaris_core::ChatMessage>,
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
    #[serde(default)]
    accepted_boundary: Option<uuid::Uuid>,
    #[serde(default)]
    task: Option<TaskId>,
    subject: Option<AgentId>,
    last_event: Option<EventSeq>,
    #[serde(default)]
    last_output_ids: Vec<String>,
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
        self.evaluate_at(task_id, evidence, check_results, None)
            .await
    }

    pub(crate) async fn evaluate_at(
        &self,
        task_id: TaskId,
        evidence: AcceptanceEvidence<'_>,
        check_results: &[CheckResult],
        execution: Option<ReviewContext<'_>>,
    ) -> RoleResult<VerificationOutcome> {
        let dod = evidence.dod;
        let deterministic = deterministic_outcome(dod, check_results);
        if !deterministic.missing_checks.is_empty() {
            return Err(RoleError::new(
                "semantic review requires current deterministic checks",
            ));
        }
        if !deterministic.passed {
            return Ok((deterministic, TokenUsage::default()));
        }
        // Only semantic model requests share the review timeline.
        let mut history = self.history.lock().await;
        let subject = evidence
            .subject
            .map_or_else(|| "none".into(), |id| id.to_string());
        let stream = format!("review:{subject}");
        let (cache_key, trigger) = if let Some((store, quality)) = &self.chat {
            *history = store
                .context_state(task_id, *quality, &stream)
                .await
                .map_err(|error| RoleError::new(error.to_string()))?
                .unwrap_or_default();
            let context = store
                .load_app_settings()
                .await
                .map_err(|error| RoleError::new(error.to_string()))?
                .context;
            (
                format!("polaris:quality:{quality}:{subject}"),
                context.trigger_bytes.filter(|_| context.enabled),
            )
        } else {
            (self.cache_key.clone(), None)
        };
        let accepted = execution.as_ref().and_then(|context|context.accepted);
        let boundary = accepted.map(|message|message.id);
        if history.accepted_boundary != boundary {
            *history=ReviewHistory::default();
        }
        let evidence_signature = crate::util::hash(
            &serde_json::json!({
                "subject":evidence.subject, "goal":evidence.goal, "dod":dod,
                "proposal":evidence.proposal, "workspace":evidence.workspace_changes,
                "output":evidence.tool_output, "events":evidence.events, "checks":check_results,
            })
            .to_string(),
        );
        if self.chat.is_some() {
            if let Some((signature, verdict)) = &history.last_verdict {
                if signature == &evidence_signature {
                    return Ok((verdict.clone(), TokenUsage::default()));
                }
            }
        }
        let checks: Vec<_> = check_results
            .iter()
            .map(|check| {
                let mut value = serde_json::to_value(check).expect("check result is serializable");
                let payload = value.to_string();
                let id = format!("check:{}", crate::util::hash(&payload));
                value["evidence_id"] = id.clone().into();
                (id, value)
            })
            .collect();
        let outputs: Vec<_> = evidence
            .tool_output
            .iter()
            .map(|output| {
                let id = format!("output:{}", crate::util::hash(output));
                (
                    id.clone(),
                    serde_json::json!({"evidence_id": id, "excerpt": output}),
                )
            })
            .collect();
        let empty = ReviewHistory::default();
        let mut fresh = history.subject != evidence.subject
            || history.task.is_some_and(|task| task != task_id)
            || trigger.is_some_and(|limit| {
                serde_json::to_vec(&history.messages)
                    .expect("messages are serializable")
                    .len() as u64
                    >= limit
            });
        let mut spent = TokenUsage::default();
        // Small submissions remain direct. Large receipt sets start with
        // source references, using the same open-evidence protocol as budget
        // recovery rather than requiring the executor to restate anything.
        let initial_receipt_room = (64_u64 * 1024)
            .min(execution.as_ref().and_then(|c|c.task_tokens_left).unwrap_or(u64::MAX));
        let mut by_reference = evidence.tool_output.iter().map(|text|text.len() as u64).sum::<u64>() > initial_receipt_room;
        let mut opened = HashSet::new();
        let (submission, parsed, usage) = loop {
            let base = if fresh { &empty } else { &*history };
            let mut submission = base.submission(&evidence, &checks, &outputs, accepted);
            if by_reference {
                let mut update: serde_json::Value = serde_json::from_str(&submission.content).expect("generated QA submission");
                for item in update["new_tool_output_excerpts"].as_array_mut().expect("receipt list") {
                    let Some(id) = item["evidence_id"].as_str() else { continue };
                    let Some(text) = item["excerpt"].as_str() else { continue };
                    if !opened.contains(id) {
                        let original = serde_json::from_str::<serde_json::Value>(text).ok();
                        let operation = original.as_ref().and_then(|v|v["observation"].as_str())
                            .unwrap_or(text).lines().next().unwrap_or_default();
                        let mut reference = serde_json::json!({"evidence_id":id, "source_bytes":text.len(),
                            "operation":crate::executor::truncate(operation,240)});
                        if let Some(source) = original {
                            for field in ["source_message_id","seq","task_id","agent_id","event_seq"] {
                                if let Some(value)=source.get(field) { reference[field]=value.clone(); }
                            }
                        }
                        *item = reference;
                    }
                }
                if !opened.is_empty() {
                    update["opened_evidence"] = serde_json::json!(outputs.iter()
                        .filter(|(id,_)|opened.contains(id)).map(|(_,body)|body).collect::<Vec<_>>());
                }
                update["available_evidence"] = "Some authorized tool receipts are represented by their ID and operation. If a missing body is necessary for acceptance, return {\"open_evidence\":[\"evidence_id\"]} before deciding. Operation labels never prove an omitted result. Other original criteria and check results still apply.".into();
                submission.content = update.to_string();
            }
            let mut messages = base.messages.clone();
            messages.push(submission.clone());
            let request = self.client.complete(message_request(
                &self.model,
                include_str!("../../../prompts/qa.md"),
                Some(cache_key.clone()),
                messages,
            ));
            let result = if let Some(context) = &execution {
                let need = std::iter::once(context.information_need)
                    .chain(dod.criteria.iter().chain(&dod.checks).map(String::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                let frame = crate::acquisition::Frame {
                    workspace: context.workspace.to_owned(),
                    need,
                    task_tokens_left:context.task_tokens_left.map(|left|left.saturating_sub(u64::from(spent.total()))),
                    ..Default::default()
                };
                crate::acquisition::FRAME.scope(frame, request).await
            } else {
                request.await
            };
            match result {
                Ok(mut response) => {
                    if by_reference {
                        let (decision, usage) = parse_response::<ReviewDecision>(response)?;
                        spent.add(usage);
                        match decision {
                            ReviewDecision::Verdict(verdict) => break (submission, verdict, spent),
                            ReviewDecision::Open { open_evidence } => {
                                let before = opened.len();
                                for id in open_evidence {
                                    if outputs.iter().any(|(known, _)| *known == id) {
                                        opened.insert(id);
                                    }
                                }
                                if opened.len() == before {
                                    return Err(RoleError {message:"Independent review requested no new available evidence.".into(), usage:spent, budget_blocked:false});
                                }
                                continue;
                            }
                        }
                    }
                    response.usage.add(spent);
                    let (parsed, usage) = parse_response::<ParsedOutcome>(response)?;
                    break (submission, parsed, usage);
                }
                // The delta only makes sense alongside its accepted prefix. Rebuild every
                // current receipt, including earlier observations, when the prefix no longer fits.
                Err(error @ LlmError::TaskBudget { remaining, embedding_tokens, .. }) => {
                    spent.embedding_tokens = spent.embedding_tokens.saturating_add(embedding_tokens);
                    if remaining == 0 { return Err(RoleError::from_model(error, spent)); }
                    if !base.messages.is_empty() { fresh = true; }
                    else if !by_reference && !outputs.is_empty() { by_reference = true; }
                    else { return Err(RoleError::from_model(error, spent)); }
                }
                Err(LlmError::ContextLength) if !base.messages.is_empty() => fresh = true,
                Err(LlmError::ContextLength) if !by_reference && !outputs.is_empty() => by_reference = true,
                Err(error) => return Err(RoleError::from_model(error, spent)),
            }
        };
        let verdict = Message {
            role: Role::Assistant,
            images: Vec::new(),
            content: serde_json::to_string(&parsed).expect("review outcome is serializable"),
        };
        if fresh {
            *history = ReviewHistory::default();
        }
        history.accepted_boundary = boundary;
        history.task = Some(task_id);
        history.messages.extend([submission, verdict]);
        history.subject = evidence.subject;
        history.goal = evidence.goal.to_owned();
        history.last_event = evidence
            .events
            .last()
            .map(|event| event.seq)
            .or(history.last_event);
        // A receipt only listed by reference was never seen in this review's
        // prompt history. A later revision must still be able to reopen it.
        history.last_output_ids = if by_reference { Vec::new() } else { outputs.iter().map(|(id, _)| id.clone()).collect() };
        history
            .evidence_ids
            .extend(checks.into_iter().chain(outputs.into_iter().filter(|(id, _)| !by_reference || opened.contains(id))).map(|(id, _)| id));
        let outcome = VerificationOutcome {
            passed: parsed.passed,
            independent_reviewed: true,
            missing_checks: Vec::new(),
            reason: parsed.reason,
            criteria: if dod.criteria.is_empty() {
                parsed.criteria
            } else {
                dod.criteria.clone()
            },
            failed_checks: Vec::new(),
            check_results: check_results.to_vec(),
        };
        history.last_verdict = Some((evidence_signature, outcome.clone()));
        if let Some((store, quality)) = &self.chat {
            store
                .put_context_state(task_id, *quality, &stream, &*history)
                .await
                .map_err(|error| RoleError::new(error.to_string()))?;
        }
        Ok((outcome, usage))
    }
}

impl ReviewHistory {
    fn submission(
        &self,
        evidence: &AcceptanceEvidence<'_>,
        checks: &[(String, serde_json::Value)],
        outputs: &[(String, serde_json::Value)],
        accepted: Option<&polaris_core::ChatMessage>,
    ) -> Message {
        let new_subject = self.messages.is_empty();
        let last_event = if new_subject { None } else { self.last_event };
        let new_events: Vec<_> = evidence
            .events
            .iter()
            .filter(|event| last_event.is_none_or(|last_seq| event.seq > last_seq))
            .collect();
        let previous_output = &self.last_output_ids;
        let overlap = (0..=previous_output.len().min(outputs.len()))
            .rev()
            .find(|&count| {
                previous_output[previous_output.len() - count..]
                    .iter()
                    .eq(outputs[..count].iter().map(|(id, _)| id))
            })
            .unwrap_or(0);
        let encode = |(id, value): &(String, serde_json::Value)| {
            if self.evidence_ids.contains(id) {
                serde_json::json!({"evidence_id": id})
            } else {
                value.clone()
            }
        };
        let mut update = serde_json::json!({
            "review_subject": evidence.subject,
            "new_review_subject": new_subject,
            "dod": evidence.dod,
            "executor_summary": evidence.proposal,
            "workspace_evidence": evidence.workspace_changes,
            "new_execution_events": new_events,
            "new_tool_output_excerpts": outputs[overlap..].iter().map(encode).collect::<Vec<_>>(),
            "check_results": checks.iter().map(encode).collect::<Vec<_>>(),
        });
        if let Some(message) = accepted.filter(|_|new_subject) {
            update["previously_accepted_delivery"] = serde_json::json!({
                "id":message.id,"seq":message.seq,"observed_at":message.timestamp,"historical_answer":message.content,
            });
        }
        if new_subject || self.goal != evidence.goal {
            update["goal"] = evidence.goal.into();
        }
        Message {
            role: Role::User,
            images: Vec::new(),
            content: update.to_string(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReviewDecision {
    Open { open_evidence: Vec<String> },
    Verdict(ParsedOutcome),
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
    async fn exhausted_history_reopens_with_all_current_receipts_and_no_output_cap() {
        #[derive(Default)]
        struct Bounded(std::sync::Mutex<Vec<LlmRequest>>);
        #[async_trait::async_trait]
        impl LlmClient for Bounded {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                assert!(request.max_tokens.is_none());
                let bytes: usize = request.messages.iter().map(|m| m.content.len()).sum();
                self.0.lock().unwrap().push(request);
                if bytes > 11_000 {
                    return Err(LlmError::ContextLength);
                }
                Ok(LlmResponse {
                    replay: None,
                    text: r#"{"passed":true,"reason":"Reviewed"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }
        let client = Arc::new(Bounded::default());
        let gate = QualityGate::new(client.clone(), ModelId::new("finite-window"));
        let task = TaskId::new();
        let subject = Some(AgentId::new());
        let dod = Verification {
            criteria: vec!["viewport".into()],
            checks: vec!["layout-test".into()],
        };
        let check = CheckResult {
            command: "layout-test".into(),
            exit_code: 0,
            stdout: "verified widths".into(),
            stderr: String::new(),
            truncated: false,
        };
        let events: Vec<_> = (1..=2)
            .map(|seq| polaris_core::Event {
                seq: EventSeq(seq),
                task_id: task,
                agent_id: subject,
                timestamp: chrono::Utc::now(),
                kind: polaris_core::EventKind::TaskTitleChanged {
                    title: format!("observation {seq}"),
                },
                executor_intent: None,
            })
            .collect();
        let outputs = ["observed width 13px".into(), "observed width 15px".into()];
        let first = "first offer ".repeat(550);
        let second = "revised offer ".repeat(500);
        for (index, proposal) in [&first, &second].into_iter().enumerate() {
            gate.evaluate(
                task,
                AcceptanceEvidence {
                    subject,
                    goal: "Check popover",
                    dod: &dod,
                    proposal,
                    workspace_changes: Some("style.css"),
                    tool_output: &outputs[..=index],
                    events: &events[..=index],
                },
                std::slice::from_ref(&check),
            )
            .await
            .unwrap();
        }
        {
            let requests = client.0.lock().unwrap();
            assert_eq!(requests.len(), 3);
            let parse = |request: &LlmRequest| {
                serde_json::from_str::<serde_json::Value>(&request.messages.last().unwrap().content)
                    .unwrap()
            };
            let rejected = parse(&requests[1]);
            assert!(rejected.get("goal").is_none());
            assert!(rejected["check_results"][0].get("stdout").is_none());
            assert_eq!(
                rejected["new_execution_events"].as_array().unwrap().len(),
                1
            );
            assert_eq!(requests[2].messages.len(), 1);
            let fresh = parse(&requests[2]);
            assert_eq!(fresh["goal"], "Check popover");
            assert_eq!(fresh["dod"]["criteria"][0], "viewport");
            assert_eq!(fresh["executor_summary"], second);
            assert_eq!(fresh["workspace_evidence"], "style.css");
            assert_eq!(fresh["new_execution_events"].as_array().unwrap().len(), 2);
            assert_eq!(fresh["new_tool_output_excerpts"][0]["excerpt"], outputs[0]);
            assert_eq!(fresh["new_tool_output_excerpts"][1]["excerpt"], outputs[1]);
            assert_eq!(fresh["check_results"][0]["stdout"], "verified widths");
            assert!(!requests[2].messages[0].content.contains(&first));

            // A single complete submission that cannot fit surfaces the provider error exactly once.
        }
        let too_long = "wide".repeat(4000);
        let error = gate
            .evaluate(
                TaskId::new(),
                AcceptanceEvidence {
                    subject,
                    goal: "new task",
                    dod: &dod,
                    proposal: &too_long,
                    workspace_changes: None,
                    tool_output: &[],
                    events: &[],
                },
                &[check],
            )
            .await
            .unwrap_err();
        assert_eq!(error.message, LlmError::ContextLength.to_string());
        assert_eq!(client.0.lock().unwrap().len(), 4);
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
