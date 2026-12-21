//! Independent review. Only a fresh, explicit decision can request a workspace check.

mod agent;
pub(crate) mod midrun;
mod output;
use output::{open_output, Sources};

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod eval_tests;

const PROMPT: &str = concat!(
    include_str!("../../../prompts/qa.md"),
    r#"
To request missing originals, return {"open_evidence":["evidence_id"]} with only new IDs from this review. Wait for the receipts before deciding."#
);

use crate::verification::{CheckResult, ReviewVerdict, VerificationOutcome};
use crate::llm::{LlmClient, LlmError, Message, ModelId, Role, TokenUsage};
use crate::roles::{message_request, parse_response, RoleError, RoleResult};
use polaris_core::{AgentId, Verification, EventSeq, TaskId};
use serde::{Deserialize, Serialize};
use std::{collections::{HashMap, HashSet}, path::Path, sync::Arc};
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
    pub model: &'a ModelId,
    pub workspace: &'a Path,
    pub task_tokens_left: Option<u64>,
    pub information_need: &'a str,
    pub root_delivery: bool,
    pub review_reasons: &'a [String],
    pub accepted: Option<&'a polaris_core::ChatMessage>,
    pub preferred_language: Option<&'a str>,
    pub prior_published: &'a [String],
}

impl ReviewContext<'_> {
    fn frame(&self, dod: &Verification, spent: TokenUsage) -> crate::acquisition::Frame {
        // Shell bodies are review evidence, not a second historical query.
        let need = std::iter::once(self.information_need)
            .chain(dod.criteria.iter().map(String::as_str))
            .collect::<Vec<_>>().join("\n");
        crate::acquisition::Frame {
            workspace: self.workspace.to_owned(),
            delivery: self.root_delivery,
            need,
            task_tokens_left: self.task_tokens_left.map(|left| left.saturating_sub(u64::from(spent.total()))),
            ..Default::default()
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewCheck {
    pub command: String,
    pub intent: String,
}

#[derive(Debug)]
pub(crate) enum ReviewStep {
    Verdict(ReviewVerdict),
    Check(ReviewCheck),
}

pub struct QualityGate {
    client: Arc<dyn LlmClient>,
    model: ModelId,
    store: Arc<crate::Store>,
    quality: AgentId,
    subject_locks: std::sync::Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    limits: Option<polaris_core::ModelLimits>,
    context: Option<polaris_core::ContextSettings>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct ReviewHistory {
    last_turn: Option<(String,uuid::Uuid)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage_returned_for: Option<uuid::Uuid>,
    #[serde(default)]
    accepted_boundary: Option<uuid::Uuid>,
    #[serde(default)]
    task: Option<TaskId>,
    subject: Option<AgentId>,
    last_event: Option<EventSeq>,
    #[serde(default)]
    last_output_ids: Vec<String>,
    #[serde(default)]
    output_aliases: HashMap<String, String>,
    #[serde(default)]
    check_aliases: HashMap<String, String>,
    #[serde(default)]
    next_output_id: u32,
    #[serde(default)]
    next_check_id: u32,
    goal: String,
    evidence_ids: HashSet<String>,
    last_verdict: Option<(String, ReviewVerdict)>,
}

/// Kept only by the executing subject while its requested check runs.
/// No prompt reconstruction or native session survives the current delivery.
pub(crate) struct PendingReview {
    session: ReviewSession,
    scope: String,
    command: String,
    history: ReviewHistory,
    checks: HashSet<String>,
    check_digests: HashSet<String>,
}

enum ReviewSession {
    Agent(crate::llm::agent_evidence::Session),
    Api(uuid::Uuid),
}

fn signature(value: impl Serialize) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &value).expect("serializable review evidence");
    format!("{:x}", digest.finalize())
}

impl QualityGate {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId, store: Arc<crate::Store>, quality: AgentId) -> Self {
        Self {
            client,
            model,
            store,
            quality,
            subject_locks: std::sync::Mutex::new(HashMap::new()),
            limits: None,
            context: None,
        }
    }

    fn subject_lock(&self, subject: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .subject_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = locks.get(subject).and_then(std::sync::Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(subject.to_owned(), Arc::downgrade(&lock));
        lock
    }

    pub(crate) fn with_limits(mut self, limits: Option<polaris_core::ModelLimits>) -> Self {
        self.limits = limits;
        self
    }

    pub(crate) fn with_context(mut self, context: polaris_core::ContextSettings) -> Self {
        self.context = Some(context);
        self
    }

    async fn review_error(
        &self,
        task: TaskId,
        stream: &str,
        consumed: Option<uuid::Uuid>,
        attempted: uuid::Uuid,
        error: LlmError,
        spent: TokenUsage,
    ) -> RoleError {
        // The previous decision may still be needed to reopen its evidence.
        // A wrapper can also fail after committing a newer receipt. Only mark
        // the actual stored turn if this error returns its usage to the caller.
        let reported = error.reported_usage().map(|_| attempted.to_string());
        if consumed.is_some() || reported.is_some() {
            let result = sqlx::query(
                "UPDATE context_state
                 SET body=json_set(body,'$.usage_returned_for',json_extract(body,'$.last_turn[1]'))
                 WHERE task_id=? AND agent_id=? AND stream=?
                   AND json_extract(body,'$.last_turn[1]') IN (?,?)",
            )
            .bind(task.to_string())
            .bind(self.quality.to_string())
            .bind(stream)
            .bind(consumed.map(|id| id.to_string()))
            .bind(reported)
            .execute(&self.store.pool)
            .await;
            if let Err(storage) = result {
                tracing::warn!(%storage, "could not mark returned review usage");
            }
        }
        RoleError::from_model(error, spent)
    }

    pub(crate) async fn audit_midrun(
        &self,
        model: Option<&ModelId>,
        input: &midrun::MidrunAuditInput<'_>,
    ) -> (midrun::MidrunAuditOutcome, TokenUsage, u64) {
        let subject_key = input.subject.to_string();
        let subject_lock = self.subject_lock(&subject_key);
        let _guard = subject_lock.lock().await;

        let active_model = model.unwrap_or(&self.model);
        let (mut outcome, usage, latency_ms) =
            midrun::run_midrun_audit(self.client.as_ref(), active_model, input).await;

        let secrets = self.store.cached_secrets().await;
        let redact = |s: &str| crate::secrets::redact_with_secrets(s, secrets.as_deref());
        match &mut outcome {
            midrun::MidrunAuditOutcome::OnTrack { rationale } => {
                *rationale = redact(rationale);
            }
            midrun::MidrunAuditOutcome::CourseCorrect {
                preserve,
                correction,
                rationale,
                ..
            } => {
                for item in preserve.iter_mut() {
                    *item = redact(item);
                }
                *correction = redact(correction);
                *rationale = redact(rationale);
            }
            midrun::MidrunAuditOutcome::Skipped { reason, .. } => {
                *reason = redact(reason);
            }
        }

        let transport = crate::profile::client_transport(self.client.as_ref());
        let profile = self
            .store
            .resolve_prompt_profile_for(&active_model.id, None);
        let (kind, deviation_types, preserved_count, skip_reason) = match &outcome {
            midrun::MidrunAuditOutcome::OnTrack { .. } => (
                crate::calibration::BehaviorEventKind::MidrunAuditOnTrack,
                Vec::new(),
                0usize,
                None,
            ),
            midrun::MidrunAuditOutcome::CourseCorrect {
                deviation_types,
                preserve,
                ..
            } => (
                crate::calibration::BehaviorEventKind::MidrunAuditCourseCorrect,
                deviation_types
                    .iter()
                    .map(|d| d.as_str())
                    .collect::<Vec<_>>(),
                preserve.len(),
                None,
            ),
            midrun::MidrunAuditOutcome::Skipped { reason, .. } => (
                crate::calibration::BehaviorEventKind::MidrunAuditSkipped,
                Vec::new(),
                0usize,
                Some(reason.as_str()),
            ),
        };
        let detail_json = serde_json::json!({
            "step": input.trigger.step,
            "audit_index": input.trigger.audit_index,
            "trigger": input.trigger.primary.label(),
            "verdict": outcome.label(),
            "deviation_types": deviation_types,
            "preserved_count": preserved_count,
            "latency_ms": latency_ms,
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "skip_reason": skip_reason,
        })
        .to_string();
        self.store
            .record_behavior_event(crate::calibration::BehaviorEventInput {
                task_id: input.task_id,
                workspace: String::new(),
                agent_id: Some(self.quality),
                role: polaris_core::AgentRole::QualityGate,
                connection_id: String::new(),
                model: active_model.id.clone(),
                transport,
                profile,
                kind,
                detail: Some(detail_json),
            })
            .await;

        (outcome, usage, latency_ms)
    }

    pub async fn evaluate(
        &self,
        task_id: TaskId,
        evidence: AcceptanceEvidence<'_>,
        check_results: &[CheckResult],
    ) -> RoleResult<VerificationOutcome> {
        let (decision, usage) = self.evaluate_at(task_id, evidence, check_results, None, &mut None).await?;
        match decision {
            ReviewStep::Verdict(outcome) => Ok((outcome.with_checks(check_results), usage)),
            ReviewStep::Check(_) => Err(RoleError { message: "No workspace for independent check".into(),
                usage, budget_blocked: false }),
        }
    }

    pub(crate) async fn evaluate_at(
        &self,
        task_id: TaskId,
        evidence: AcceptanceEvidence<'_>,
        check_results: &[CheckResult],
        execution: Option<ReviewContext<'_>>,
        pending: &mut Option<Box<PendingReview>>,
    ) -> RoleResult<ReviewStep> {
        let previous = pending.take();
        let reviewer = self.client.agent();
        let dod = evidence.dod;
        // Report facts even on a failed or missing check. Only the reviewer
        // can judge their relevance and whether other evidence resolves them.
        let missing_checks: Vec<_> = dod.checks.iter().filter(|command|
            !check_results.iter().any(|result| &result.command == *command)
        ).cloned().collect();
        let subject = evidence.subject.map_or_else(|| "none".into(), |id| id.to_string());
        let subject_lock = self.subject_lock(&subject);
        let _guard = subject_lock.lock().await;
        let stream = format!("review:{subject}");
        let mut history = if reviewer.is_some() && previous.is_some() {
            ReviewHistory::default()
        } else {
            self.store.context_state(task_id, self.quality, &stream).await
                .map_err(|e| RoleError::new(e.to_string()))?.unwrap_or_default()
        };
        let context_settings = match &self.context {
            Some(context) => context.clone(),
            None => self.store.load_app_settings().await.map_err(|e| RoleError::new(e.to_string()))?.context,
        };
        let cache_key=format!("polaris:quality:{}:{subject}",self.quality);
        let model = execution.as_ref().map_or(&self.model, |context| context.model);
        let accepted = execution.as_ref().and_then(|context|context.accepted);
        let boundary = accepted.map(|message|message.id);
        // An independent check adds a reason for review, not a new assignment.
        let review_reasons = execution.as_ref().map_or(&[][..], |context| context.review_reasons);
        let preferred_language = execution.as_ref().and_then(|context| context.preferred_language);
        let prior_published = execution.as_ref().map_or(&[][..], |context| context.prior_published);
        // Hash directly from borrowed inputs. A review can contain megabytes of
        // receipts, which do not need a second JSON tree and a temporary string.
        // API effort is a per-request setting. A native agent's session, by
        // contrast, was started with a specific effort and cannot change it.
        let session_model = (&model.id, reviewer.map(|_| &model.effort));
        let scope = signature((
            task_id, evidence.subject, boundary, session_model, dod, evidence.goal, evidence.proposal,
            evidence.workspace_changes, evidence.events, preferred_language, prior_published,
            execution.as_ref().map(|context|
                (context.workspace.as_os_str().as_encoded_bytes(), context.information_need, context.root_delivery)),
        ));
        let evidence_signature = signature((
            &scope, &model.effort, review_reasons, evidence.tool_output, check_results,
        ));
        if let Some((signature, verdict)) = &history.last_verdict {
            if signature == &evidence_signature {
                if require_review_reason(&verdict.reason, TokenUsage::default()).is_ok() {
                    return Ok((ReviewStep::Verdict(verdict.clone()), TokenUsage::default()));
                }
                history.last_verdict = None;
                history.last_turn = None;
            }
        }
        if reviewer.is_some() {
            // Persisted cursors never imply that a native reviewer still has
            // the original prompt. Only a live continuation can supply them.
            history = ReviewHistory::default();
        }
        let mut recovered=if let Some((signature,id))=&history.last_turn {
            if signature==&evidence_signature {
                crate::llm::durable::receipt(&self.store,task_id,self.quality,&cache_key,*id)
                    .await.map_err(|e|RoleError::new(e.to_string()))?
                    .map(|response| (*id, response))
            } else {None}
        } else {None};
        let raw_checks: Vec<_> = check_results
            .iter()
            .map(|check| {
                let value = serde_json::to_value(check).expect("check result is serializable");
                let digest = signature(&value);
                (digest, value)
            })
            .collect();
        let mut spent = TokenUsage::default();
        let mut consumed_turn = None;
        // References may be chosen for new evidence before its first send.
        // An earlier review request and reply are never replaced by a new one.
        let transport = crate::profile::client_transport(self.client.as_ref());
        let resolved_profile = self.store.resolve_profile_for(
            &model.id,
            self.client.provider_protocol(),
            polaris_core::AgentRole::QualityGate,
            transport,
        );
        let qa_guidance = crate::profile::qa_guidance_for(resolved_profile.profile, &model.id);
        let qa_prompt = if qa_guidance.is_empty() {
            PROMPT.to_owned()
        } else {
            format!("{PROMPT}{qa_guidance}")
        };
        let native_review_turns = reviewer.is_some_and(|r| r.capabilities().native_review_turns);
        let tuning = polaris_core::RuntimeTuning {
            format_repairs: resolved_profile.knobs.format_repairs,
            review_receipt_kib: resolved_profile.knobs.review_receipt_kib,
            ..self.store.tuning()
        };
        let qa_workspace = execution
            .as_ref()
            .map(|c| c.workspace.to_string_lossy().into_owned())
            .unwrap_or_default();
        let initial_receipt_room = (u64::from(tuning.review_receipt_kib) * 1024)
            .min(execution.as_ref().and_then(|c|c.task_tokens_left).unwrap_or(u64::MAX));
        let mut agent_session = None;
        let mut api_receipt = None;
        let mut known_checks = HashSet::new();
        if let Some(prior) = previous.filter(|prior| {
            matches!(prior.session, ReviewSession::Agent(_)) == reviewer.is_some()
                && prior.scope == scope
                && check_results.last().is_some_and(|check|
                    check.review_intent.is_some() && check.command == prior.command)
                && prior.check_digests.iter().all(|digest| raw_checks.iter().any(|(now, _)| now == digest))
        }) {
            known_checks = prior.checks;
            match prior.session {
                ReviewSession::Agent(session) => {
                    history = prior.history;
                    agent_session = Some(session);
                }
                ReviewSession::Api(id) => api_receipt = Some(id),
            }
        }
        let assign_ids = |history: &mut ReviewHistory, raw_checks: &[(String, serde_json::Value)]| {
            let checks: Vec<_> = raw_checks
                .iter()
                .map(|(digest, value)| {
                    let mut value = value.clone();
                    let id = history.check_id_for_digest(digest);
                    value["evidence_id"] = id.clone().into();
                    (id, value)
                })
                .collect();
            let outputs: Vec<_> = evidence
                .tool_output
                .iter()
                .map(|output| (history.output_id(output), output.as_str()))
                .collect();
            (checks, outputs)
        };
        let (mut checks, mut outputs) = assign_ids(&mut history, &raw_checks);
        if history.additions(&outputs, boundary).is_none() {
            // Withdrawal or reordering invalidates a live agent's scope.
            api_receipt = None;
            if agent_session.take().is_some() {
                history = ReviewHistory::default();
                known_checks.clear();
                (checks, outputs) = assign_ids(&mut history, &raw_checks);
            }
        }
        let new_outputs = history
            .additions(&outputs, boundary)
            .unwrap_or_else(|| outputs.iter().collect());
        let check_digests: HashSet<String> = raw_checks.into_iter().map(|(digest, _)| digest).collect();
        let receipts = Receipts { outputs: &outputs, checks: &checks };
        let continuing = agent_session.is_some();
        if api_receipt.is_some() {
            // Even an identical rerun is a newly observed check, not a stale status.
            if let Some((id, _)) = checks.last() {
                known_checks.remove(id);
            }
        }
        let new_bytes = new_outputs.iter().filter(|(id, _)| !history.evidence_ids.contains(id))
            .map(|(_, text)| text.len() as u64).sum::<u64>();
        let mut by_reference = new_bytes > initial_receipt_room;
        let mut force_reference = false;
        let mut opened = HashSet::new();
        let mut requested: Option<Vec<serde_json::Value>> = None;
        let mut repair: Option<String> = None;
        let mut continue_incomplete = false;
        let mut continuations: u32 = 0;
        let mut unconfirmed = false;
        let parsed = loop {
            let can_reduce_to_reference = !new_outputs.is_empty()
                && (!by_reference
                    || (!force_reference
                        && new_outputs.iter().any(|(_, text)| {
                            text.starts_with("Runtime-validated attachment bytes for this delivery:")
                        })));
            let from_history = recovered.is_some();
            let parsed_step = if let Some((id, mut response)) = recovered.take() {
                if history.usage_returned_for == Some(id) {
                    response.usage = TokenUsage::default();
                } else {
                    consumed_turn = Some(id);
                }
                parse_response::<ReviewDecision>(response)
            } else if let Some(reviewer) = reviewer {
                Ok(agent::review(
                    reviewer,
                    model,
                    |fresh_session| {
                        let outputs_for_turn: Vec<_> = if fresh_session {
                            outputs.iter().collect()
                        } else {
                            new_outputs.clone()
                        };
                        history.submission(
                            &evidence,
                            &checks,
                            &missing_checks,
                            &outputs_for_turn,
                            accepted,
                            SubmissionOptions {
                                tuning: &tuning,
                                review_reasons,
                                preferred_language,
                                prior_published,
                                by_reference,
                                force_reference,
                                workspace: execution.is_some(),
                                unconfirmed,
                                fresh_session,
                                known_checks: (!fresh_session).then_some(&known_checks),
                            },
                        )
                    },
                    receipts,
                    execution.as_ref().map(|context| context.frame(dod, spent)),
                    &mut agent_session,
                    tuning,
                    preferred_language,
                )
                .await?)
            } else {
                let mut delta = None;
                let submission = if let Some(prompt) = &repair {
                    Message { role: Role::User, images: vec![], content: prompt.clone() }
                } else if let Some(originals) = &requested {
                    let mut body = serde_json::json!({
                        "opened_evidence": originals,
                        "review": "Continue the same acceptance review using these requested original receipts."
                    });
                    if let Some(lang) = preferred_language {
                        body["preferred_language"] = lang.into();
                    }
                    Message { role: Role::User, images: vec![], content: body.to_string() }
                } else {
                    let options = SubmissionOptions {
                        tuning: &tuning, review_reasons, preferred_language, prior_published,
                        by_reference, force_reference, workspace: execution.is_some(), unconfirmed,
                        fresh_session: false, known_checks: None,
                    };
                    if let Some(previous) = api_receipt {
                        let update = history.submission(
                            &evidence, &checks, &missing_checks, &new_outputs, accepted,
                            SubmissionOptions { known_checks: Some(&known_checks), prior_published: &[], ..options },
                        );
                        delta = Some((previous, update.content));
                        // Compaction or permission changes can replace the window
                        // after this point. The fallback needs the current originals.
                        let all = outputs.iter().collect::<Vec<_>>();
                        let bytes = outputs.iter().map(|(_, text)| text.len() as u64).sum::<u64>();
                        ReviewHistory::default().submission(
                            &evidence, &checks, &missing_checks, &all, accepted,
                            SubmissionOptions {
                                by_reference: by_reference || bytes > initial_receipt_room,
                                fresh_session: true, ..options
                            },
                        )
                    } else {
                        history.submission(&evidence, &checks, &missing_checks, &new_outputs, accepted, options)
                    }
                };
                let mut request = message_request(model, &qa_prompt, Some(cache_key.clone()), vec![submission]);
                if continue_incomplete {
                    // Unlike a malformed but committed reply, an incomplete
                    // turn did not commit its submission or requested evidence.
                    request.messages.push(Message {
                        role: Role::User,
                        images: vec![],
                        content: empty_response_repair_prompt(execution.is_some(), preferred_language),
                    });
                }
                let turn_id=uuid::Uuid::new_v4();
                let mut next=history.clone();
                next.last_turn=Some((evidence_signature.clone(),turn_id));
                next.usage_returned_for = None;
                if repair.is_some() {
                } else if requested.is_some() {
                    next.evidence_ids.extend(opened.iter().cloned());
                } else {
                    next.record_submission(task_id, &evidence, boundary, &outputs);
                    if !by_reference {next.evidence_ids.extend(new_outputs.iter().map(|(id,_)|id.clone()));}
                }
                let call=crate::llm::durable::complete_window(&context_settings,self.limits,turn_id,async {
                    crate::llm::durable::stage(stream.clone(),&next)?;
                    if let Some((previous, update)) = delta {
                        crate::llm::durable::stage_review_delta(previous, &request.messages[0].content, update);
                    }
                    self.client.complete(request).await
                });
                let (result, extra_usage,_) = if let Some(context) = &execution {
                    crate::acquisition::FRAME.scope(context.frame(dod, spent),call).await
                } else {call.await};
                spent.add(extra_usage);
                let failure = |error, usage| {
                    self.review_error(task_id, &stream, consumed_turn, turn_id, error, usage)
                };
                match result {
                    Ok(response) => {
                        self.store
                            .record_behavior_event(crate::calibration::BehaviorEventInput {
                                task_id,
                                workspace: qa_workspace.clone(),
                                agent_id: Some(self.quality),
                                role: polaris_core::AgentRole::QualityGate,
                                connection_id: String::new(),
                                model: model.id.clone(),
                                transport,
                                profile: resolved_profile.profile,
                                kind: crate::calibration::BehaviorEventKind::Turn,
                                detail: None,
                            })
                            .await;
                        history=next;
                        consumed_turn = Some(turn_id);
                        requested = None;
                        repair = None;
                        continue_incomplete = false;
                        parse_response::<ReviewDecision>(response)
                    }
                    Err(error @ LlmError::Incomplete { usage }) if continuations < tuning.format_repairs => {
                        // A wrapper can fail after the transport committed a
                        // decision. Leave recovery to the recorded turn in
                        // that case, without asking for a second check.
                        let receipt = crate::llm::durable::receipt(
                            &self.store, task_id, self.quality, &cache_key, turn_id,
                        ).await;
                        if !matches!(receipt, Ok(None)) {
                            return Err(failure(error, spent).await);
                        }
                        self.store
                            .record_behavior_event(crate::calibration::BehaviorEventInput {
                                task_id,
                                workspace: qa_workspace.clone(),
                                agent_id: Some(self.quality),
                                role: polaris_core::AgentRole::QualityGate,
                                connection_id: String::new(),
                                model: model.id.clone(),
                                transport,
                                profile: resolved_profile.profile,
                                kind: crate::calibration::BehaviorEventKind::FormatRepair,
                                detail: Some("incomplete".into()),
                            })
                            .await;
                        if let Some(billed) = usage { spent.add(billed); }
                        continuations += 1;
                        continue_incomplete = true;
                        continue;
                    }
                    // Only the as-yet unsent submission may be reduced to source
                    // references. Never throw away the accepted review timeline.
                    Err(error @ LlmError::TaskBudget { remaining, embedding_tokens, .. }) => {
                        spent.embedding_tokens = spent.embedding_tokens.saturating_add(embedding_tokens);
                        if remaining > 0 && requested.is_none() && repair.is_none() && can_reduce_to_reference {
                            by_reference = true;
                            force_reference = true;
                            continue;
                        }
                        return Err(failure(error, spent).await);
                    }
                    Err(LlmError::ContextLength) if requested.is_none() && repair.is_none() && can_reduce_to_reference => {
                        by_reference = true;
                        force_reference = true;
                        continue;
                    },
                    Err(error) => return Err(failure(error, spent).await),
                }
            };
            let (decision, usage) = match parsed_step {
                Ok(parsed) => parsed,
                Err(error) => {
                    spent.add(error.usage);
                    self.store
                        .record_behavior_event(crate::calibration::BehaviorEventInput {
                            task_id,
                            workspace: qa_workspace.clone(),
                            agent_id: Some(self.quality),
                            role: polaris_core::AgentRole::QualityGate,
                            connection_id: String::new(),
                            model: model.id.clone(),
                            transport,
                            profile: resolved_profile.profile,
                            kind: crate::calibration::BehaviorEventKind::FormatRepair,
                            detail: Some("parse_error".into()),
                        })
                        .await;
                    if continuations < tuning.format_repairs {
                        continuations += 1;
                        tracing::warn!(
                            attempt = continuations,
                            max = tuning.format_repairs,
                            reason = %error.message,
                            "quality gate response did not contain a clear decision; requesting continuation"
                        );
                        repair = Some(decision_repair_prompt(execution.is_some(), &error.message, false, preferred_language));
                        continue;
                    }
                    history.last_turn = None;
                    let _ = self.store.put_context_state(task_id, self.quality, &stream, &history).await;
                    return Err(RoleError { message: error.message, usage: spent, budget_blocked: false });
                }
            };
            spent.add(usage);
            match decision {
                ReviewDecision::Verdict(verdict) => {
                    if verdict.reason.trim().is_empty() {
                        if !native_review_turns && continuations < tuning.format_repairs {
                            continuations += 1;
                            self.store
                                .record_behavior_event(crate::calibration::BehaviorEventInput {
                                    task_id,
                                    workspace: qa_workspace.clone(),
                                    agent_id: Some(self.quality),
                                    role: polaris_core::AgentRole::QualityGate,
                                    connection_id: String::new(),
                                    model: model.id.clone(),
                                    transport,
                                    profile: resolved_profile.profile,
                                    kind: crate::calibration::BehaviorEventKind::FormatRepair,
                                    detail: Some("empty_reason".into()),
                                })
                                .await;
                            tracing::warn!(
                                attempt = continuations,
                                max = tuning.format_repairs,
                                "quality gate verdict omitted reason; requesting continuation"
                            );
                            repair = Some(empty_reason_repair_prompt(preferred_language));
                            continue;
                        }
                        if reviewer.is_none() {
                            history.last_turn = None;
                            let _ = self.store.put_context_state(task_id, self.quality, &stream, &history).await;
                        }
                        require_review_reason(&verdict.reason, spent)?;
                    }
                    break verdict;
                }
                ReviewDecision::Check { run_check } => {
                    // A stored model response is not authorization for a second
                    // dispatch. Consume the decision before releasing the lock.
                    let decision_turn = history.last_turn.take();
                    history.last_verdict = None;
                    if !continuing {
                        self.store.put_context_state(task_id, self.quality, &stream, &history).await
                            .map_err(|error| RoleError::new(error.to_string()))?;
                    }
                    if from_history {
                        unconfirmed = true;
                        continue;
                    }
                    if execution.is_none() && !native_review_turns && continuations < tuning.format_repairs {
                        continuations += 1;
                        tracing::warn!(
                            attempt = continuations,
                            max = tuning.format_repairs,
                            "quality gate requested run_check without workspace; requesting continuation"
                        );
                        repair = Some(no_workspace_repair_prompt(preferred_language));
                        continue;
                    }
                    if run_check.command.trim().is_empty() || run_check.intent.trim().is_empty() {
                        if !native_review_turns && continuations < tuning.format_repairs {
                            continuations += 1;
                            tracing::warn!(
                                attempt = continuations,
                                max = tuning.format_repairs,
                                "quality gate requested empty run_check; requesting continuation"
                            );
                            repair = Some(empty_check_repair_prompt(preferred_language));
                            continue;
                        }
                        return Err(RoleError { message: "Review check needs a command and purpose".into(),
                            usage: spent, budget_blocked: false });
                    }
                    let continuation = agent_session.map(ReviewSession::Agent).or_else(|| {
                        decision_turn.map(|(_, id)| ReviewSession::Api(id))
                    });
                    if let Some(session) = continuation {
                        history.record_submission(task_id, &evidence, boundary, &outputs);
                        *pending = Some(Box::new(PendingReview {
                            session,
                            scope,
                            history,
                            command: run_check.command.clone(),
                            checks: checks.into_iter().map(|(id, _)| id).collect(),
                            check_digests,
                        }));
                    }
                    return Ok((ReviewStep::Check(run_check), spent));
                }
                ReviewDecision::Open {open_evidence}=>{
                    let mut next=Vec::new();
                    for id in open_evidence {
                        if opened.contains(&id) { continue; }
                        if let Some(original) = receipts.original(&id) {
                            opened.insert(id);
                            next.push(original);
                        }
                    }
                    if next.is_empty() {
                        if !native_review_turns && continuations < tuning.format_repairs {
                            continuations += 1;
                            self.store
                                .record_behavior_event(crate::calibration::BehaviorEventInput {
                                    task_id,
                                    workspace: qa_workspace.clone(),
                                    agent_id: Some(self.quality),
                                    role: polaris_core::AgentRole::QualityGate,
                                    connection_id: String::new(),
                                    model: model.id.clone(),
                                    transport,
                                    profile: resolved_profile.profile,
                                    kind: crate::calibration::BehaviorEventKind::FormatRepair,
                                    detail: Some("open_evidence_loop".into()),
                                })
                                .await;
                            tracing::warn!(
                                attempt = continuations,
                                max = tuning.format_repairs,
                                "quality gate requested no new available evidence; requesting continuation"
                            );
                            repair = Some(no_new_evidence_repair_prompt(execution.is_some(), preferred_language));
                            continue;
                        }
                        if reviewer.is_none() {
                            history.last_turn = None;
                            let _ = self.store.put_context_state(task_id, self.quality, &stream, &history).await;
                        }
                        return Err(RoleError{message:"Independent review requested no new available evidence.".into(),usage:spent,budget_blocked:false});
                    }
                    requested=Some(next);
                }
            }
        };
        let usage = spent;
        let outcome = ReviewVerdict {
            passed: parsed.passed,
            independent_reviewed: true,
            missing_checks,
            reason: parsed.reason,
            criteria: if dod.criteria.is_empty() {
                parsed.criteria
            } else {
                dod.criteria.clone()
            },
        };
        if continuing {
            history = ReviewHistory::default();
        }
        history.last_verdict = Some((evidence_signature, outcome.clone()));
        self.store.put_context_state(task_id,self.quality,&stream,&history).await
            .map_err(|error|RoleError::new(error.to_string()))?;
        Ok((ReviewStep::Verdict(outcome), usage))
    }
}

// Retain a borrowed reference to every tool body. Most are only ever
// represented by their IDs, including on native review continuations.
#[derive(Clone, Copy)]
struct Receipts<'a> {
    outputs: &'a [(String, &'a str)],
    checks: &'a [(String, serde_json::Value)],
}

impl Receipts<'_> {
    fn original(&self, id: &str) -> Option<serde_json::Value> {
        self.outputs.iter().find(|(known, _)| known == id)
            .map(|(_, text)| open_output(id, text))
            .or_else(|| self.checks.iter().find(|(known, _)| known == id).map(|(_, value)| value.clone()))
    }
}

struct SubmissionOptions<'a> {
    tuning: &'a polaris_core::RuntimeTuning,
    review_reasons: &'a [String],
    preferred_language: Option<&'a str>,
    prior_published: &'a [String],
    by_reference: bool,
    force_reference: bool,
    workspace: bool,
    unconfirmed: bool,
    fresh_session: bool,
    known_checks: Option<&'a HashSet<String>>,
}

fn compact_review_event(event: &polaris_core::Event) -> serde_json::Value {
    use polaris_core::EventKind;
    let mut obj = serde_json::Map::new();
    match &event.kind {
        EventKind::ToolCall(call) => {
            obj.insert("tool".into(), call.tool.clone().into());
            if let Some(file) = &call.file {
                obj.insert("file".into(), file.clone().into());
            }
            if let Some(command) = &call.command {
                obj.insert("command".into(), command.clone().into());
            }
            if let Some(lines) = call.lines_changed {
                obj.insert("lines_changed".into(), lines.into());
            }
            if let Some(code) = call.exit_code {
                obj.insert("exit_code".into(), code.into());
            }
            if let Some(timeout) = &call.timeout {
                obj.insert("timeout".into(), serde_json::json!(timeout));
            }
            if let Some(error) = &call.error {
                obj.insert("error".into(), error.clone().into());
            }
            if let Some(required) = call.required {
                obj.insert("required".into(), required.into());
            }
        }
        EventKind::SelfReport {
            current_action,
            completed,
            blocked,
            self_assessment,
            ..
        } => {
            obj.insert("type".into(), "self_report".into());
            obj.insert("current_action".into(), current_action.clone().into());
            if !completed.is_empty() {
                obj.insert("completed".into(), serde_json::json!(completed));
            }
            if let Some(blocked) = blocked {
                obj.insert("blocked".into(), blocked.clone().into());
            }
            if let Some(assessment) = self_assessment {
                obj.insert("self_assessment".into(), assessment.clone().into());
            }
        }
        EventKind::ExecutorExited { exit_code, reason } => {
            obj.insert("type".into(), "executor_exited".into());
            obj.insert("exit_code".into(), (*exit_code).into());
            obj.insert("reason".into(), reason.clone().into());
        }
        other => {
            if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(other) {
                obj = map;
            }
        }
    }
    if let Some(intent) = &event.executor_intent {
        obj.insert("intent".into(), intent.clone().into());
    }
    serde_json::Value::Object(obj)
}

impl ReviewHistory {
    fn output_id(&mut self, text: &str) -> String {
        let digest = crate::util::hash(text);
        if let Some(id) = self.output_aliases.get(&digest) {
            return id.clone();
        }
        self.next_output_id = self.next_output_id.saturating_add(1);
        let id = format!("O{}", self.next_output_id);
        self.output_aliases.insert(digest, id.clone());
        id
    }

    fn check_id_for_digest(&mut self, digest: &str) -> String {
        if let Some(id) = self.check_aliases.get(digest) {
            return id.clone();
        }
        self.next_check_id = self.next_check_id.saturating_add(1);
        let id = format!("C{}", self.next_check_id);
        self.check_aliases.insert(digest.to_owned(), id.clone());
        id
    }

    fn record_submission(
        &mut self, task: TaskId, evidence: &AcceptanceEvidence<'_>,
        boundary: Option<uuid::Uuid>, outputs: &[(String, &str)],
    ) {
        self.accepted_boundary = boundary;
        self.task = Some(task);
        self.subject = evidence.subject;
        self.goal = evidence.goal.to_owned();
        self.last_event = evidence.events.last().map(|event| event.seq).or(self.last_event);
        // A listed reference is distinct from an opened original.
        self.last_output_ids = outputs.iter().map(|(id, _)| id.clone()).collect();
    }

    /// A new check can be inserted before the unchanged descendant reports.
    /// Walk the prior sequence once and send only the inserted observations.
    fn additions<'a>(
        &self, outputs: &'a [(String, &'a str)], boundary: Option<uuid::Uuid>,
    ) -> Option<Vec<&'a (String, &'a str)>> {
        if self.task.is_none() || self.accepted_boundary != boundary { return None; }
        let mut previous = self.last_output_ids.iter().peekable();
        let added = outputs.iter().filter(|(id, _)| previous.next_if_eq(&id).is_none()).collect();
        previous.next().is_none().then_some(added)
    }

    fn submission(
        &self,
        evidence: &AcceptanceEvidence<'_>,
        checks: &[(String, serde_json::Value)],
        missing_checks: &[String],
        outputs: &[&(String, &str)],
        accepted: Option<&polaris_core::ChatMessage>,
        options: SubmissionOptions<'_>,
    ) -> Message {
        let by_reference = options.by_reference;
        let new_subject = self.task.is_none() || self.accepted_boundary != accepted.map(|message|message.id);
        let last_event = self.last_event;
        let new_events: Vec<_> = evidence
            .events
            .iter()
            .filter(|event| last_event.is_none_or(|last_seq| event.seq > last_seq))
            .map(compact_review_event)
            .collect();
        // The tool timeline already carries each run's observation. The
        // decision needs the status of every current check, even if the same
        // command and bytes were seen before. Keep its full streams addressable
        // separately, including when the timeline was clipped or compacted.
        let encode_check = |(id, value): &(String, serde_json::Value)| {
            if options.known_checks.is_some_and(|known| known.contains(id)) {
                return serde_json::json!({"evidence_id": id, "exit_code": value["exit_code"]});
            }
            let stdout = value["stdout"].as_str().unwrap_or_default();
            let stderr = value["stderr"].as_str().unwrap_or_default();
            let mut receipt = serde_json::json!({
                "evidence_id":id, "command":value["command"], "exit_code":value["exit_code"],
                "truncated":value["truncated"], "stdout_bytes":stdout.len(), "stderr_bytes":stderr.len()
            });
            // A fresh agent has no previous turn. The independent review
            // command may also be outside the subject's execution timeline.
            if let Some(intent) = value.get("review_intent") {
                receipt["review_intent"] = intent.clone();
            }
            if by_reference || options.fresh_session || value.get("review_intent").is_some() || evidence.tool_output.is_empty() {
                for (field, text) in [("stdout_tail", stdout), ("stderr_tail", stderr)] {
                    if !text.is_empty() {
                        let mut start = text.len().saturating_sub(options.tuning.review_tail_bytes as usize);
                        while !text.is_char_boundary(start) { start += 1; }
                        receipt[field] = text[start..].into();
                    }
                }
            }
            receipt
        };
        let mut sources = Sources::default();
        let encode_output = |(id, text): &(String, &str)| {
            if self.evidence_ids.contains(id) {
                return serde_json::json!({"evidence_id": id});
            }
            let inline_attachment_manifest = !options.force_reference
                && text.starts_with("Runtime-validated attachment bytes for this delivery:");
            if !by_reference || inline_attachment_manifest {
                return open_output(id, text);
            }
            sources.reference(id, text, options.tuning.review_operation_bytes as usize)
        };
        let mut update = serde_json::json!({
            "review_subject": evidence.subject,
            "workspace_check_available": options.workspace,
            "new_review_subject": new_subject,
            "new_execution_events": new_events,
            "new_tool_output_excerpts": outputs.iter().copied().map(encode_output).collect::<Vec<_>>(),
            "checks_without_current_receipt": missing_checks,
            "check_results": checks.iter().map(encode_check).collect::<Vec<_>>(),
        });
        sources.attach(&mut update);
        if !options.review_reasons.is_empty() {
            update["review_reasons"] = serde_json::json!(options.review_reasons);
        }
        if let Some(lang) = options.preferred_language {
            update["preferred_language"] = lang.into();
        }
        if !options.prior_published.is_empty() {
            update["prior_published_replies"] = serde_json::json!(options.prior_published);
            update["incremental_correction_mode"] = serde_json::json!(
                "The earlier reply/replies in prior_published_replies are already visible to the user in the chat thread. \
                 executor_summary is a follow-up correction stating what was wrong and what was fixed; \
                 evaluate the combined user-visible answer and do not require repeating unchanged parts."
            );
        }
        if options.known_checks.is_some() {
            update["review"] = "Continue the same review with updated check results. The proposal, criteria and workspace snapshot are unchanged.".into();
        } else {
            update["dod"] = serde_json::json!(evidence.dod);
            update["executor_summary"] = evidence.proposal.into();
            update["workspace_evidence"] = evidence.workspace_changes.into();
        }
        if options.unconfirmed {
            update["interrupted_review"] = "A prior check decision has no confirmed result. Reassess the actual state before choosing your next action.".into();
        }
        if by_reference {
            update["available_evidence"] = "Some authorized tool receipts are represented by their ID and operation. If a missing body is necessary for acceptance, use open_evidence before deciding. Operation labels never prove an omitted result. Other original criteria and check results still apply.".into();
        }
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
#[serde(untagged, deny_unknown_fields)]
enum ReviewDecision {
    Check { run_check: ReviewCheck },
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

fn require_review_reason(reason: &str, usage: TokenUsage) -> Result<(), RoleError> {
    if reason.trim().is_empty() {
        return Err(RoleError {
            message: "独立质检未说明验收依据".into(),
            usage,
            budget_blocked: false,
        });
    }
    Ok(())
}

fn review_language_reminder(
    preferred_language: Option<&str>,
    include_check_intent: bool,
) -> String {
    let fields = if include_check_intent {
        "`reason`, `criteria`, and `run_check.intent`"
    } else {
        "`reason` and `criteria`"
    };
    match preferred_language {
        Some(lang) => format!(" Write {fields} in {lang}."),
        None => format!(" Write {fields} in the user's language."),
    }
}

pub(super) fn decision_repair_prompt(
    workspace: bool,
    detail: &str,
    text_open_evidence: bool,
    preferred_language: Option<&str>,
) -> String {
    let schema = if workspace {
        r#"either {"passed":true|false,"criteria":["..."],"reason":"..."} or {"run_check":{"command":"...","intent":"..."}}"#
    } else {
        r#"{"passed":true|false,"criteria":["..."],"reason":"..."}"#
    };
    let open_hint = if text_open_evidence {
        " Do not return {\"open_evidence\":...} as text; call the open_evidence tool if you need an original receipt, then return the final JSON decision."
    } else {
        ""
    };
    let lang = review_language_reminder(preferred_language, workspace);
    format!(
        "Your previous response was not accepted as a clear review decision ({detail}). Continue this review and return ONLY one raw JSON object with no surrounding prose: {schema}.{open_hint}{lang}"
    )
}

pub(super) fn empty_response_repair_prompt(
    workspace: bool,
    preferred_language: Option<&str>,
) -> String {
    let schema = if workspace {
        r#"{"passed":true|false,"criteria":["..."],"reason":"..."} or {"run_check":{"command":"...","intent":"..."}}"#
    } else {
        r#"{"passed":true|false,"criteria":["..."],"reason":"..."}"#
    };
    let lang = review_language_reminder(preferred_language, workspace);
    format!(
        "Your previous turn ended without a final review decision. Continue this review from the already inspected evidence and return ONLY one raw JSON object with no surrounding prose: {schema}.{lang}"
    )
}

pub(super) fn empty_reason_repair_prompt(preferred_language: Option<&str>) -> String {
    let target = preferred_language.unwrap_or("the user's language");
    format!(
        "Your previous verdict had an empty `reason`. Continue this review and return ONLY one complete JSON verdict object with a non-empty `reason` citing the specific supporting evidence or defect in {target}."
    )
}

pub(super) fn empty_check_repair_prompt(preferred_language: Option<&str>) -> String {
    let lang = review_language_reminder(preferred_language, true);
    format!(
        "Your previous `run_check` was missing a non-empty `command` or `intent`. Return ONLY one raw JSON object: either a complete {{\"run_check\":{{\"command\":\"...\",\"intent\":\"...\"}}}} or a final verdict {{\"passed\":true|false,\"criteria\":[\"...\"],\"reason\":\"...\"}}.{lang}"
    )
}

pub(super) fn no_workspace_repair_prompt(preferred_language: Option<&str>) -> String {
    let lang = review_language_reminder(preferred_language, false);
    format!(
        "No workspace is available to execute `run_check` in this review. Continue using the available evidence and return ONLY one raw JSON verdict object: {{\"passed\":true|false,\"criteria\":[\"...\"],\"reason\":\"...\"}}.{lang}"
    )
}

fn no_new_evidence_repair_prompt(
    workspace: bool,
    preferred_language: Option<&str>,
) -> String {
    let schema = if workspace {
        r#"{"passed":true|false,"criteria":["..."],"reason":"..."} or {"run_check":{"command":"...","intent":"..."}}"#
    } else {
        r#"{"passed":true|false,"criteria":["..."],"reason":"..."}"#
    };
    let lang = review_language_reminder(preferred_language, workspace);
    format!(
        "None of the requested `open_evidence` IDs were new available evidence IDs for this review. Either request only new listed IDs or continue using already available evidence and return ONLY one raw JSON object: {schema}.{lang}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{LlmError, LlmRequest, LlmResponse};
    pub(super) async fn gate(client: Arc<dyn LlmClient>, model: &str) -> (tempfile::TempDir, QualityGate, TaskId) {
        let dir=tempfile::tempdir().unwrap();
        let store=Arc::new(crate::Store::open(dir.path().join("review.db")).await.unwrap());
        let task=store.queue_task("review".into(),dir.path().to_str().unwrap(),true).await.unwrap();
        let quality=AgentId::new();
        // Review tests exercise the same context owner as production.
        let client=crate::llm::durable::scoped(client,store.clone(),task,quality);
        (dir,QualityGate::new(client,ModelId::new(model),store,quality),task)
    }
    struct Review;

    #[async_trait::async_trait]
    impl LlmClient for Review {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let input: serde_json::Value =
                serde_json::from_str(&request.messages.last().unwrap().content).unwrap();
            let current = input["check_results"][0]["exit_code"].as_i64();
            let absent = input["checks_without_current_receipt"].as_array().unwrap();
            assert_eq!(absent.is_empty(), current.is_some());
            Ok(LlmResponse { tool_calls: vec![], replay: None,
                text: serde_json::json!({"passed":current == Some(0),
                    "criteria":["Existing tests pass"],"reason":"Checked the evidence"}).to_string(),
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
                Ok(LlmResponse { tool_calls: vec![], replay: None,
                    text: r#"{"passed":false,"reason":"Verify the latest delta"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let client = Arc::new(Revisions::default());
        let (_dir,gate,task)=gate(client.clone(),"review").await;
        let dod = Verification { criteria: vec![], checks: vec![] };
        let first = AgentId::new();
        let second = AgentId::new();
        let shared = "common check output and observations. ".repeat(120);
        for (subject, goal, evidence) in [
            (first, "Fix layout", vec![shared.clone(), "descendant report".into()]),
            (first, "Fix layout", vec![shared.clone(), "new".into(), "descendant report".into()]),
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
        assert_eq!(update["new_tool_output_excerpts"][0]["operation"], "new");
        assert_eq!(update["new_tool_output_excerpts"][0]["evidence_id"], "O3");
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
        assert_eq!(independent["new_tool_output_excerpts"][1]["operation"], "integrated");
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
                Ok(LlmResponse { tool_calls: vec![],
                    replay: None,
                    text: r#"{"passed":true,"reason":"Reviewed"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }
        let client = Arc::new(Bounded::default());
        let (_dir,gate,task)=gate(client.clone(),"finite-window").await;
        let mut settings=gate.store.load_app_settings().await.unwrap();
        settings.context.enabled=false;
        settings.tuning.review_receipt_kib=64;
        gate.store.save_app_settings(&settings).await.unwrap();
        let subject = Some(AgentId::new());
        let dod = Verification {
            criteria: vec!["viewport".into()],
            checks: vec!["layout-test".into()],
        };
        let check = CheckResult {
            command: "layout-test".into(),
            review_intent: None,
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
                task,
                AcceptanceEvidence {
                    subject:Some(AgentId::new()),
                    goal: "new review",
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
        let (_dir,gate,task)=gate(Arc::new(Review),"review").await;
        let explicit = Verification { criteria: vec![], checks: vec!["test".into()] };
        let evidence = || AcceptanceEvidence {
            subject: None, goal: "Fix the regression", dod: &explicit,
            proposal: "The tests pass", workspace_changes: Some("modified: src/test.ts"),
            tool_output: &[], events: &[],
        };
        let (missing, _) = gate.evaluate(task, evidence(), &[]).await.unwrap();
        assert!(missing.independent_reviewed && !missing.passed);
        assert_eq!(missing.missing_checks, ["test"]);
        assert!(missing.check_results.is_empty());
        for exit_code in [1, 0] {
            let check = CheckResult {
                command: "test".into(), exit_code, stdout: "current output".into(),
                review_intent: None,
                stderr: "current error".into(), truncated: false,
            };
            let checks = [check];
            let (outcome, _) = gate.evaluate(task, evidence(), &checks).await.unwrap();
            let (cached, usage) = gate.evaluate(task, evidence(), &checks).await.unwrap();
            assert_eq!(usage.total(), 0);
            assert_eq!(cached.check_results[0].stdout, "current output");
            assert_eq!(cached.check_results[0].stderr, "current error");
            if exit_code != 0 {
                assert_eq!(cached.failed_checks[0].tail, "current output\ncurrent error");
            }
            assert!(outcome.independent_reviewed);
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
        let id="O1";
        provider.answers.lock().unwrap().extend([
            serde_json::json!({"open_evidence":[id,id]}).to_string(),
            serde_json::json!({"passed":true,"reason":"checked original"}).to_string(),
        ]);
        let gate=QualityGate::new(durable::scoped(provider.clone(),store.clone(),task,quality),
            ModelId::from("gpt-test"),store,quality);
        let dod=Verification {criteria:vec![],checks:vec![]};
        // The timeline retains both occurrences. An explicit request for
        // their shared content ID should still return the body just once.
        let outputs=vec![body.clone(),body.clone()];
        let (outcome,_)=gate.evaluate(task,AcceptanceEvidence{subject:Some(AgentId::new()),goal:"review evidence",
            dod:&dod,proposal:"verified delivery",workspace_changes:None,tool_output:&outputs,events:&[]},&[]).await.unwrap();
        assert!(outcome.passed);
        let windows=provider.windows.lock().unwrap();
        assert_eq!(windows.len(),2);
        assert!(!serde_json::to_string(&windows[0].input).unwrap().contains("ORIGINAL_RECEIPT_END"));
        assert!(windows[1].input.starts_with(&windows[0].input));
        let requests=provider.requests.lock().unwrap();
        let appended=requests[1].response_input();
        assert_eq!(appended.len(),1);
        let update:serde_json::Value=serde_json::from_str(appended[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(update["opened_evidence"].as_array().unwrap().len(),1);
        assert_eq!(update["opened_evidence"][0]["excerpt"],body);
        assert!(update.get("review_subject").is_none());
    }


    #[tokio::test]
    async fn review_lists_large_receipts_once_and_can_open_a_check_on_demand() {
        use crate::llm::{durable, native_fixture::NativeFixture};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(dir.path().join("review.db")).await.unwrap());
        let task = store.queue_task("review".into(), dir.path().to_str().unwrap(), true).await.unwrap();
        let quality = AgentId::new();
        let subject = Some(AgentId::new());
        let provider = Arc::new(NativeFixture::default());
        let check = CheckResult {
            command: "verify".into(), exit_code: 7,
            review_intent: None,
            stdout: format!("ORIGINAL_BODY{}", "测".repeat(24_000)),
            stderr: "specific failure".into(), truncated: false,
        };
        let id = "C1";
        provider.answers.lock().unwrap().extend([
            serde_json::json!({"open_evidence":[id]}).to_string(),
            serde_json::json!({"passed":false,"reason":"Missing result"}).to_string(),
            serde_json::json!({"passed":true,"reason":"New evidence supplied"}).to_string(),
        ]);
        let gate = QualityGate::new(durable::scoped(provider.clone(),store.clone(),task,quality),
            ModelId::from("gpt-test"),store,quality);
        let dod = Verification { criteria:vec![], checks:vec![check.command.clone()] };
        let outputs = [format!("$ verify\n{}", check.stdout), "next result".into()];
        for index in 0..2 {
            let (verdict,_) = gate.evaluate(task, AcceptanceEvidence {
                subject, goal:"review evidence", dod:&dod, proposal:"delivery",
                workspace_changes:None, tool_output:&outputs[..=index], events:&[],
            }, if index == 0 { std::slice::from_ref(&check) } else { &[] }).await.unwrap();
            assert_eq!(verdict.passed, index == 1);
        }
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(),3);
        let parse = |request:&LlmRequest| serde_json::from_str::<serde_json::Value>(
            request.response_input().last().unwrap()["content"].as_str().unwrap()).unwrap();
        let first = parse(&requests[0]);
        let header = &first["check_results"][0];
        assert_eq!(header["evidence_id"], id);
        assert_eq!(header["exit_code"], 7);
        assert_eq!(header["stdout_bytes"], check.stdout.len());
        assert_eq!(header["stderr_tail"], check.stderr);
        assert!(first.to_string().len() < 4_096);
        assert!(!first.to_string().contains("ORIGINAL_BODY"));
        let opened = parse(&requests[1]);
        assert_eq!(opened["opened_evidence"][0]["stdout"], check.stdout);
        assert_eq!(opened["opened_evidence"][0]["stderr"], check.stderr);
        let revision = parse(&requests[2]);
        assert_eq!(revision["new_tool_output_excerpts"].as_array().unwrap().len(),1);
        assert_eq!(revision["new_tool_output_excerpts"][0]["operation"], "next result");
        assert!(!revision.to_string().contains("ORIGINAL_BODY"));
    }

    #[tokio::test]
    async fn distinct_subjects_review_concurrently_while_same_subject_serializes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Barrier;

        struct ConcurrentClient {
            barrier: Arc<Barrier>,
            in_flight: AtomicUsize,
            max_in_flight: AtomicUsize,
        }

        #[async_trait::async_trait]
        impl LlmClient for ConcurrentClient {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(now, Ordering::SeqCst);
                let payload: serde_json::Value =
                    serde_json::from_str(&request.messages.last().unwrap().content).unwrap();
                // Compact event & short ID invariants: never expose current_event_seqs or 64-hex hashes.
                assert!(payload.get("current_event_seqs").is_none());
                assert_eq!(payload["new_tool_output_excerpts"][0]["evidence_id"], "O1");
                assert_eq!(payload["check_results"][0]["evidence_id"], "C1");
                // Both distinct subjects must reach this barrier simultaneously.
                self.barrier.wait().await;
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                Ok(LlmResponse {
                    tool_calls: vec![],
                    replay: None,
                    text: r#"{"passed":true,"reason":"并发质检通过"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }

        let client = Arc::new(ConcurrentClient {
            barrier: Arc::new(Barrier::new(2)),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        });
        let (_dir, gate, task) = gate(client.clone(), "review").await;
        let gate = Arc::new(gate);
        let dod = Verification::default();
        let check = CheckResult {
            command: "cargo test".into(),
            review_intent: None,
            exit_code: 0,
            stdout: "ok".into(),
            stderr: String::new(),
            truncated: false,
        };
        let outputs = ["small receipt".to_owned()];

        let eval_subject = |gate: Arc<QualityGate>, subject: AgentId, proposal: &'static str| {
            let dod = dod.clone();
            let check = check.clone();
            let outputs = outputs.clone();
            tokio::spawn(async move {
                gate.evaluate(
                    task,
                    AcceptanceEvidence {
                        subject: Some(subject),
                        goal: "parallel check",
                        dod: &dod,
                        proposal,
                        workspace_changes: Some("modified: src/lib.rs"),
                        tool_output: &outputs,
                        events: &[],
                    },
                    &[check],
                )
                .await
            })
        };

        let first = AgentId::new();
        let second = AgentId::new();
        let (r1, r2) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            async {
                tokio::join!(
                    eval_subject(gate.clone(), first, "child A"),
                    eval_subject(gate.clone(), second, "child B"),
                )
            },
        )
        .await
        .expect("distinct subjects must not block each other behind a global QA lock");
        assert!(r1.unwrap().unwrap().0.passed);
        assert!(r2.unwrap().unwrap().0.passed);
        assert_eq!(client.max_in_flight.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn same_subject_reviews_remain_serialized() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct SerialCheck {
            in_flight: AtomicUsize,
            max_in_flight: AtomicUsize,
        }
        #[async_trait::async_trait]
        impl LlmClient for SerialCheck {
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                Ok(LlmResponse {
                    tool_calls: vec![],
                    replay: None,
                    text: r#"{"passed":true,"reason":"串行核对通过"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }
        let client = Arc::new(SerialCheck {
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        });
        let (_dir, gate, task) = gate(client.clone(), "review").await;
        let gate = Arc::new(gate);
        let subject = AgentId::new();
        let dod = Verification::default();
        let run_one = |gate: Arc<QualityGate>, proposal: &'static str| {
            let dod = dod.clone();
            tokio::spawn(async move {
                gate.evaluate(
                    task,
                    AcceptanceEvidence {
                        subject: Some(subject),
                        goal: "same subject",
                        dod: &dod,
                        proposal,
                        workspace_changes: None,
                        tool_output: &[],
                        events: &[],
                    },
                    &[],
                )
                .await
            })
        };
        let (a, b) = tokio::join!(run_one(gate.clone(), "v1"), run_one(gate.clone(), "v2"));
        assert!(a.unwrap().unwrap().0.passed);
        assert!(b.unwrap().unwrap().0.passed);
        assert_eq!(client.max_in_flight.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn verdict_without_supporting_reason_is_rejected() {
        struct EmptyReason;
        #[async_trait::async_trait]
        impl LlmClient for EmptyReason {
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                Ok(LlmResponse {
                    tool_calls: vec![],
                    replay: None,
                    text: r#"{"passed":true,"reason":"   "}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }
        let (_dir, gate, task) = gate(Arc::new(EmptyReason), "review").await;
        let dod = Verification::default();
        let err = gate
            .evaluate(
                task,
                AcceptanceEvidence {
                    subject: Some(AgentId::new()),
                    goal: "Verify both criteria",
                    dod: &dod,
                    proposal: "Both criteria are done",
                    workspace_changes: Some("added: alpha.env"),
                    tool_output: &[],
                    events: &[],
                },
                &[],
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("依据") || err.message.contains("evidence"), "{}", err.message);
    }
    #[tokio::test]
    async fn invalid_cached_verdict_is_not_reused() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Default)]
        struct Evidence(AtomicUsize);
        #[async_trait::async_trait]
        impl LlmClient for Evidence {
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(LlmResponse {
                    tool_calls: vec![],
                    replay: None,
                    text: r#"{"passed":true,"reason":"Checked both expected values"}"#.into(),
                    usage: TokenUsage::default(),
                })
            }
        }
        let client = Arc::new(Evidence::default());
        let (_dir, gate, task) = gate(client.clone(), "review").await;
        let subject = AgentId::new();
        let dod = Verification::default();
        let evidence = || AcceptanceEvidence {
            subject: Some(subject), goal: "Verify two readiness flags", dod: &dod,
            proposal: "Both flags are set", workspace_changes: None,
            tool_output: &[], events: &[],
        };
        assert!(gate.evaluate(task, evidence(), &[]).await.unwrap().0.passed);
        let stream = format!("review:{subject}");
        let mut state: ReviewHistory = gate.store.context_state(task, gate.quality, &stream)
            .await.unwrap().unwrap();
        state.last_verdict.as_mut().unwrap().1.reason = " ".into();
        gate.store.put_context_state(task, gate.quality, &stream, &state).await.unwrap();
        let (updated, _) = gate.evaluate(task, evidence(), &[]).await.unwrap();
        assert!(updated.passed);
        assert_eq!(updated.reason, "Checked both expected values");
        assert!(gate.evaluate(task, evidence(), &[]).await.unwrap().0.passed);
        assert_eq!(client.0.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn api_review_continues_after_malformed_json_and_empty_reason() {
        use std::sync::Mutex;
        struct Scripted(Mutex<std::collections::VecDeque<String>>, Mutex<Vec<LlmRequest>>);
        #[async_trait::async_trait]
        impl LlmClient for Scripted {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let mut requests = self.1.lock().unwrap();
                requests.push(request);
                let text = self.0.lock().unwrap().pop_front().expect("scripted reply");
                Ok(LlmResponse {
                    tool_calls: vec![],
                    replay: None,
                    text,
                    usage: TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        cached_input_tokens: (requests.len() != 2).then_some(4),
                        ..Default::default()
                    },
                })
            }
        }
        let client = Arc::new(Scripted(
            Mutex::new(
                [
                    "核对完成，看起来没有问题。".to_owned(),
                    r#"{"passed":true,"reason":"   "}"#.to_owned(),
                    r#"{"passed":true,"reason":"已核对实际修改与测试输出"}"#.to_owned(),
                ]
                .into(),
            ),
            Mutex::new(Vec::new()),
        ));
        let (_dir, gate, task) = gate(client.clone(), "review").await;
        let dod = Verification::default();
        let (outcome, usage) = gate
            .evaluate(
                task,
                AcceptanceEvidence {
                    subject: Some(AgentId::new()),
                    goal: "Verify delivery",
                    dod: &dod,
                    proposal: "Done",
                    workspace_changes: None,
                    tool_output: &[],
                    events: &[],
                },
                &[],
            )
            .await
            .unwrap();
        assert!(outcome.passed);
        assert_eq!(outcome.reason, "已核对实际修改与测试输出");
        assert_eq!(usage.total(), 45);
        // The middle repair had no cache breakdown. Its input cannot be
        // counted as uncached when this review settles as a single event.
        assert_eq!(usage.cached_input_tokens, None);
        let requests = client.1.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[1]
            .messages
            .last()
            .unwrap()
            .content
            .contains("not accepted as a clear review decision"));
        assert!(requests[2]
            .messages
            .last()
            .unwrap()
            .content
            .contains("empty `reason`"));
    }

    #[tokio::test]
    async fn api_review_exhausted_continuations_fail_closed_and_clear_bad_last_turn() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Default)]
        struct AlwaysProse(AtomicUsize);
        #[async_trait::async_trait]
        impl LlmClient for AlwaysProse {
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(LlmResponse {
                    tool_calls: vec![],
                    replay: None,
                    text: "我还在考虑怎么回复。".into(),
                    usage: TokenUsage {
                        input_tokens: 10,
                        output_tokens: 2,
                        ..Default::default()
                    },
                })
            }
        }
        let client = Arc::new(AlwaysProse::default());
        let (_dir, gate, task) = gate(client.clone(), "review").await;
        let subject = AgentId::new();
        let dod = Verification::default();
        let err = gate
            .evaluate(
                task,
                AcceptanceEvidence {
                    subject: Some(subject),
                    goal: "Verify delivery",
                    dod: &dod,
                    proposal: "Done",
                    workspace_changes: None,
                    tool_output: &[],
                    events: &[],
                },
                &[],
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("invalid role response"), "{}", err.message);
        assert_eq!(client.0.load(Ordering::Relaxed), 3);
        assert_eq!(err.usage.total(), 36);
        let stream = format!("review:{subject}");
        let state: ReviewHistory = gate
            .store
            .context_state(task, gate.quality, &stream)
            .await
            .unwrap()
            .unwrap();
        assert!(state.last_turn.is_none());
    }

    #[tokio::test]
    async fn subject_locks_reclaim_dropped_entries_and_recover_from_poison() {
        struct DummyClient;
        #[async_trait::async_trait]
        impl LlmClient for DummyClient {
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                unreachable!()
            }
        }
        let (_dir, gate, _task) = gate(Arc::new(DummyClient), "review").await;

        let l1 = gate.subject_lock("subj-a");
        let l1_again = gate.subject_lock("subj-a");
        assert!(Arc::ptr_eq(&l1, &l1_again));
        drop(l1);
        drop(l1_again);

        // Acquiring another subject lock should reclaim dropped Weak entries.
        let _l2 = gate.subject_lock("subj-b");
        {
            let map = gate.subject_locks.lock().unwrap();
            assert!(!map.contains_key("subj-a"));
            assert!(map.contains_key("subj-b"));
        }

        // Poison the outer std::sync::Mutex and verify subject_lock recovers safely.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = gate.subject_locks.lock().unwrap();
            panic!("intentional poison");
        }));
        assert!(gate.subject_locks.is_poisoned());
        let recovered = gate.subject_lock("subj-c");
        assert_eq!(Arc::strong_count(&recovered), 1);
    }

}
