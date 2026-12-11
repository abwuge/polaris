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
    limits: Option<polaris_core::ModelLimits>,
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
            limits: None,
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

    pub(crate) fn with_limits(mut self, limits: Option<polaris_core::ModelLimits>) -> Self {
        self.limits = limits;
        self
    }

    async fn persist(&self, task: TaskId, stream: &str, history: &ReviewHistory) -> RoleResult<()> {
        if let Some((store, quality)) = &self.chat {
            store.put_context_state(task, *quality, stream, history).await
                .map_err(|error| RoleError::new(error.to_string()))?;
        }
        Ok(((), TokenUsage::default()))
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
        let (cache_key, context_settings) = if let Some((store, quality)) = &self.chat {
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
                context,
            )
        } else {
            if history.task.is_some_and(|task| task != task_id) || history.subject != evidence.subject {
                *history = ReviewHistory::default();
            }
            (format!("{}:{task_id}:{subject}", self.cache_key), polaris_core::ContextSettings::default())
        };
        let accepted = execution.as_ref().and_then(|context|context.accepted);
        let boundary = accepted.map(|message|message.id);
        let evidence_signature = crate::util::hash(
            &serde_json::json!({
                "subject":evidence.subject, "accepted_boundary":boundary, "goal":evidence.goal, "dod":dod,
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
        let mut spent = TokenUsage::default();
        // References may be chosen for new evidence before its first send.
        // An earlier review request and reply are never replaced by a new one.
        let initial_receipt_room = (64_u64 * 1024)
            .min(execution.as_ref().and_then(|c|c.task_tokens_left).unwrap_or(u64::MAX));
        let mut by_reference = outputs.iter().filter(|(id, _)| !history.evidence_ids.contains(id))
            .map(|(_, value)| value["excerpt"].as_str().map_or(0, |s|s.len() as u64)).sum::<u64>() > initial_receipt_room;
        let mut opened = HashSet::new();
        let mut requested: Option<Vec<String>> = None;
        let parsed = loop {
            let mut submission = if let Some(ids) = &requested {
                Message { role: Role::User, images: vec![],
                    content: serde_json::json!({
                        "opened_evidence": outputs.iter().filter(|(id,_)|ids.contains(id))
                            .map(|(_,body)|body).collect::<Vec<_>>(),
                        "review": "Continue the same acceptance review using these requested original receipts."
                    }).to_string() }
            } else {
                history.submission(&evidence, &checks, &outputs, accepted)
            };
            if requested.is_none() && by_reference {
                let mut update: serde_json::Value = serde_json::from_str(&submission.content).expect("generated QA submission");
                for item in update["new_tool_output_excerpts"].as_array_mut().expect("receipt list") {
                    let Some(id) = item["evidence_id"].as_str() else { continue };
                    let Some(text) = item["excerpt"].as_str() else { continue };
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
                update["available_evidence"] = "Some authorized tool receipts are represented by their ID and operation. If a missing body is necessary for acceptance, return {\"open_evidence\":[\"evidence_id\"]} before deciding. Operation labels never prove an omitted result. Other original criteria and check results still apply.".into();
                submission.content = update.to_string();
            }
            let mut messages = history.messages.clone();
            messages.push(submission.clone());
            let request = crate::llm::durable::complete_window(self.client.as_ref(), message_request(
                &self.model, include_str!("../../../prompts/qa.md"), Some(cache_key.clone()), messages,
            ), &context_settings, self.limits);
            let (result, compact_usage) = if let Some(context) = &execution {
                let need = std::iter::once(context.information_need)
                    .chain(dod.criteria.iter().chain(&dod.checks).map(String::as_str))
                    .collect::<Vec<_>>().join("\n");
                let frame = crate::acquisition::Frame {
                    workspace: context.workspace.to_owned(), need,
                    task_tokens_left:context.task_tokens_left.map(|left|left.saturating_sub(u64::from(spent.total()))),
                    ..Default::default()
                };
                crate::acquisition::FRAME.scope(frame, request).await
            } else { request.await };
            spent.add(compact_usage);
            match result {
                Ok(response) => {
                    // Commit each successful exchange, including open-evidence
                    // decisions and parse failures. Native replay already has
                    // the exact assistant output; never append a second copy.
                    history.messages.push(submission);
                    if response.replay.is_none() {
                        history.messages.push(Message { role: Role::Assistant, images: vec![], content: response.text.clone() });
                    }
                    if let Some(ids) = requested.take() {
                        history.evidence_ids.extend(ids.iter().cloned());
                        opened.extend(ids);
                    } else {
                        history.accepted_boundary = boundary;
                        history.task = Some(task_id);
                        history.subject = evidence.subject;
                        history.goal = evidence.goal.to_owned();
                        history.last_event = evidence.events.last().map(|event|event.seq).or(history.last_event);
                        history.last_output_ids = if by_reference { Vec::new() } else { outputs.iter().map(|(id,_)|id.clone()).collect() };
                        history.evidence_ids.extend(checks.iter().map(|(id,_)|id.clone()));
                        if !by_reference { history.evidence_ids.extend(outputs.iter().map(|(id,_)|id.clone())); }
                    }
                    self.persist(task_id, &stream, &history).await?;
                    let (decision, usage) = parse_response::<ReviewDecision>(response)?;
                    spent.add(usage);
                    match decision {
                        ReviewDecision::Verdict(verdict) => break verdict,
                        ReviewDecision::Open { open_evidence } => {
                            let mut next = Vec::new();
                            for id in open_evidence {
                                if outputs.iter().any(|(known,_)|*known==id)
                                    && !opened.contains(&id) && !next.contains(&id) {
                                    next.push(id);
                                }
                            }
                            if next.is_empty() {
                                return Err(RoleError {message:"Independent review requested no new available evidence.".into(),usage:spent,budget_blocked:false});
                            }
                            requested = Some(next);
                        }
                    }
                }
                // Only the as-yet unsent submission may be reduced to source
                // references. Never throw away the accepted review timeline.
                Err(error @ LlmError::TaskBudget { remaining, embedding_tokens, .. }) => {
                    spent.embedding_tokens = spent.embedding_tokens.saturating_add(embedding_tokens);
                    if remaining > 0 && requested.is_none() && !by_reference && !outputs.is_empty() {
                        by_reference = true;
                    } else { return Err(RoleError::from_model(error, spent)); }
                }
                Err(LlmError::ContextLength) if requested.is_none() && !by_reference && !outputs.is_empty() => by_reference = true,
                Err(error) => return Err(RoleError::from_model(error, spent)),
            }
        };
        let usage = spent;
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
        let new_subject = self.messages.is_empty() || self.accepted_boundary != accepted.map(|message|message.id);
        let last_event = self.last_event;
        let new_events: Vec<_> = evidence
            .events
            .iter()
            .filter(|event| last_event.is_none_or(|last_seq| event.seq > last_seq))
            .collect();
        let previous_output = &self.last_output_ids;
        let overlap = if new_subject { 0 } else { (0..=previous_output.len().min(outputs.len()))
            .rev()
            .find(|&count| {
                previous_output[previous_output.len() - count..]
                    .iter()
                    .eq(outputs[..count].iter().map(|(id, _)| id))
            })
            .unwrap_or(0) };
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
            "current_event_seqs": evidence.events.iter().map(|event| event.seq).collect::<Vec<_>>(),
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
    async fn exhausted_non_native_review_does_not_rebuild_accepted_history() {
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
            let result = gate.evaluate(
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
            .await;
            if index == 0 { result.unwrap(); }
            else { assert_eq!(result.unwrap_err().message, LlmError::ContextLength.to_string()); }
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
            // A non-native provider cannot compact this history. Both attempts
            // retain the original successful request; only unsent evidence changes.
            assert!(requests[1].response_input().starts_with(&requests[0].response_input()));
            assert!(requests[2].response_input().starts_with(&requests[0].response_input()));
            assert!(requests[2].messages[0].content.contains(&first));
            let retried = parse(&requests[2]);
            assert_eq!(retried["executor_summary"], second);
            assert_eq!(retried["new_tool_output_excerpts"][0]["source_bytes"], outputs[1].len());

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

    #[tokio::test]
    async fn native_open_evidence_appends_original_receipt_without_replacing_review() {
        use crate::llm::{durable, native_fixture::NativeFixture};
        let dir=tempfile::tempdir().unwrap();
        let store=Arc::new(crate::Store::open(&dir.path().join("review.db")).await.unwrap());
        let task=store.queue_task("review evidence".into(),dir.path().to_str().unwrap(),true).await.unwrap();
        let quality=AgentId::new();
        let provider=Arc::new(NativeFixture::default());
        let body=format!("{}ORIGINAL_RECEIPT_END","receipt line\n".repeat(6000));
        let id=format!("output:{}",crate::util::hash(&body));
        provider.answers.lock().unwrap().extend([
            serde_json::json!({"open_evidence":[id]}).to_string(),
            serde_json::json!({"passed":true,"reason":"checked original"}).to_string(),
        ]);
        let gate=QualityGate::new(durable::scoped(provider.clone(),store.clone(),task,quality),
            ModelId::from("gpt-test")).with_chat(store,quality);
        let dod=Verification {criteria:vec![],checks:vec![]};
        let outputs=vec![body.clone()];
        let (outcome,_)=gate.evaluate(task,AcceptanceEvidence{subject:Some(AgentId::new()),goal:"review evidence",
            dod:&dod,proposal:"verified delivery",workspace_changes:None,tool_output:&outputs,events:&[]},&[]).await.unwrap();
        assert!(outcome.passed);
        let windows=provider.windows.lock().unwrap();
        assert_eq!(windows.len(),2);
        assert!(!serde_json::to_string(&windows[0].logical_input).unwrap().contains("ORIGINAL_RECEIPT_END"));
        assert!(windows[1].logical_input.starts_with(&windows[0].logical_input));
        assert!(windows[1].input.starts_with(&windows[0].input));
        let appended=&windows[1].logical_input[windows[0].logical_input.len()..];
        assert_eq!(appended.len(),1);
        let update:serde_json::Value=serde_json::from_str(appended[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(update["opened_evidence"][0]["excerpt"],body);
        assert!(update.get("review_subject").is_none());
    }

}
