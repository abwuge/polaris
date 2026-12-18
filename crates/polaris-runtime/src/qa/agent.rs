//! A reviewer gets one fresh snapshot of one deliverable. It can look up
//! originals, but only the orchestrator may launch an independent check.
use super::{ParsedOutcome, Receipts, ReviewCheck, ReviewDecision};
use crate::{
    acquisition::{Frame, FRAME},
    llm::{agent_evidence, LlmError, Message, ModelId, TokenUsage},
    roles::{RoleError, RoleResult},
};
use polaris_plugin_sdk::agent::{AgentAssignment, AgentClient};
use serde::Deserialize;

#[async_trait::async_trait]
impl agent_evidence::Evidence for Receipts<'_> {
    async fn open(&self, ids: &[String]) -> Result<agent_evidence::EvidenceOpen, LlmError> {
        Ok(ids
            .iter()
            .map(|id| self.original(id))
            .collect::<Option<Vec<_>>>()
            .map_or(
                agent_evidence::EvidenceOpen::NotInScope,
                agent_evidence::EvidenceOpen::Opened,
            ))
    }
}

// The final decision must be unambiguous. In particular a tool-like request
// in text cannot open evidence or mix a command with a passing verdict.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Answer {
    Check {
        run_check: ReviewCheck,
    },
    Verdict {
        passed: bool,
        #[serde(default)]
        criteria: Vec<String>,
        reason: String,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn review(
    client: &dyn AgentClient,
    model: &ModelId,
    mut submission: impl FnMut(bool) -> Message,
    receipts: Receipts<'_>,
    frame: Option<Frame>,
    session: &mut Option<agent_evidence::Session>,
    tuning: polaris_core::RuntimeTuning,
    preferred_language: Option<&str>,
) -> RoleResult<ReviewDecision> {
    if frame.as_ref().is_some_and(|f| f.task_tokens_left.is_some()) {
        return Err(RoleError {
            message: "质检代理无法预留 token。请选择 API 连接或取消任务 token 上限。".into(),
            budget_blocked: true,
            usage: TokenUsage::default(),
        });
    }
    let max_continuations = tuning.format_repairs as usize;
    let workspace = frame.is_some();
    let originals = (workspace || !receipts.outputs.is_empty() || !receipts.checks.is_empty())
        .then_some(&receipts as &dyn agent_evidence::Evidence);
    let run_loop = async {
        let mut next_input = submission(session.is_none());
        let mut continuations = 0usize;
        let mut retry_budget = crate::llm::retry::RetryBudget::new(tuning);
        let mut total_usage = TokenUsage::default();
        loop {
            let active = if let Some(active) = session.as_mut() {
                match active.follow_up(next_input.clone()).await {
                    Ok(()) => active,
                    Err(LlmError::Transient {
                        kind,
                        retry_after,
                        detail,
                    }) => {
                        let Some(wait) = retry_budget.next_wait(
                            kind,
                            retry_after,
                            detail.as_deref(),
                        ) else {
                            *session = None;
                            return Err(RoleError::from_model(
                                LlmError::transient_with_retry(kind, retry_after, detail),
                                total_usage,
                            ));
                        };
                        tracing::warn!(
                            kind = %kind,
                            detail = detail.as_deref().unwrap_or(""),
                            retry = wait.attempt,
                            outage_probe = wait.outage_probe,
                            delay_ms = wait.delay.as_millis(),
                            "retrying quality gate agent follow-up in a fresh session"
                        );
                        *session = None;
                        next_input = submission(true);
                        if !crate::llm::retry::sleep_for_retry(wait.delay).await {
                            return Err(RoleError::from_model(
                                LlmError::transient_with_retry(kind, retry_after, detail),
                                total_usage,
                            ));
                        }
                        continue;
                    }
                    Err(error) => {
                        *session = None;
                        return Err(RoleError::from_model(error, total_usage));
                    }
                }
            } else {
                let assignment = AgentAssignment {
                    model: model.clone(),
                    instructions: concat!(
                        include_str!("../../../../prompts/qa.md"),
                        "\nFor open_evidence, copy the exact evidence_id value listed for this delivery in ",
                        "new_tool_output_excerpts or check_results. Never use event or message IDs, paths, or attachment hashes. ",
                        "If evidence_not_in_scope is returned, correct the lookup with a listed ID or use available evidence. ",
                        "Only a verdict or run_check may be returned as text."
                    )
                    .into(),
                    goal: next_input.content.clone(),
                    images: next_input.images.clone(),
                    tools: vec![],
                    fork_from: None,
                    session_key: None,
                    resume: false,
                };
                // The first check can produce this review's first original.
                // Register the read-only tool up front. Each turn authorizes only
                // the receipts actually present in its current snapshot.
                let started =
                    match agent_evidence::Session::start(client, assignment, originals.is_some())
                        .await
                    {
                        Ok(started) => started,
                        Err(LlmError::Transient {
                            kind,
                            retry_after,
                            detail,
                        }) => {
                            let Some(wait) = retry_budget.next_wait(
                                kind,
                                retry_after,
                                detail.as_deref(),
                            ) else {
                                return Err(RoleError::from_model(
                                    LlmError::transient_with_retry(kind, retry_after, detail),
                                    total_usage,
                                ));
                            };
                            tracing::warn!(
                                kind = %kind,
                                detail = detail.as_deref().unwrap_or(""),
                                retry = wait.attempt,
                                outage_probe = wait.outage_probe,
                                delay_ms = wait.delay.as_millis(),
                                "retrying quality gate agent start"
                            );
                            if !crate::llm::retry::sleep_for_retry(wait.delay).await {
                                return Err(RoleError::from_model(
                                    LlmError::transient_with_retry(kind, retry_after, detail),
                                    total_usage,
                                ));
                            }
                            continue;
                        }
                        Err(error) => return Err(RoleError::from_model(error, total_usage)),
                    };
                session.insert(started)
            };
            let text = match active.receive(originals).await {
                Ok((text, usage)) => {
                    total_usage.add(usage);
                    text
                }
                Err(LlmError::Transient {
                    kind,
                    retry_after,
                    detail,
                }) => {
                    let Some(wait) = retry_budget.next_wait(
                        kind,
                        retry_after,
                        detail.as_deref(),
                    ) else {
                        *session = None;
                        return Err(RoleError::from_model(
                            LlmError::transient_with_retry(kind, retry_after, detail),
                            total_usage,
                        ));
                    };
                    tracing::warn!(
                        kind = %kind,
                        detail = detail.as_deref().unwrap_or(""),
                        retry = wait.attempt,
                        outage_probe = wait.outage_probe,
                        delay_ms = wait.delay.as_millis(),
                        "retrying quality gate agent turn after transient failure"
                    );
                    *session = None;
                    next_input = submission(true);
                    if !crate::llm::retry::sleep_for_retry(wait.delay).await {
                        return Err(RoleError::from_model(
                            LlmError::transient_with_retry(kind, retry_after, detail),
                            total_usage,
                        ));
                    }
                    continue;
                }
                Err(error @ LlmError::Incomplete { usage }) => {
                    if let Some(billed) = usage {
                        total_usage.add(billed);
                    }
                    if continuations < max_continuations {
                        continuations += 1;
                        tracing::warn!(
                            attempt = continuations,
                            max_continuations,
                            "quality gate agent finished without final text; requesting continuation"
                        );
                        next_input = Message {
                            role: crate::llm::Role::User,
                            images: vec![],
                            content: super::empty_response_repair_prompt(
                                workspace,
                                preferred_language,
                            ),
                        };
                        continue;
                    }
                    *session = None;
                    return Err(RoleError {
                        message: error.to_string(),
                        budget_blocked: false,
                        usage: total_usage,
                    });
                }
                Err(error) => {
                    *session = None;
                    return Err(RoleError::from_model(error, total_usage));
                }
            };
            let body = agent_evidence::json_body(&text);
            let (error_message, prompt) = match serde_json::from_str::<Answer>(body) {
                Ok(Answer::Check { run_check }) if workspace => {
                    if run_check.command.trim().is_empty() || run_check.intent.trim().is_empty() {
                        (
                            "Review check needs a command and purpose".to_owned(),
                            super::empty_check_repair_prompt(preferred_language),
                        )
                    } else {
                        return Ok((ReviewDecision::Check { run_check }, total_usage));
                    }
                }
                Ok(Answer::Check { .. }) => (
                    "本次质检没有可执行检查的工作区".to_owned(),
                    super::no_workspace_repair_prompt(preferred_language),
                ),
                Ok(Answer::Verdict {
                    passed,
                    criteria,
                    reason,
                }) => {
                    if reason.trim().is_empty() {
                        (
                            "独立质检未说明验收依据".to_owned(),
                            super::empty_reason_repair_prompt(preferred_language),
                        )
                    } else {
                        return Ok((
                            ReviewDecision::Verdict(ParsedOutcome {
                                criteria,
                                passed,
                                reason,
                            }),
                            total_usage,
                        ));
                    }
                }
                Err(err) => {
                    let text_open_evidence = serde_json::from_str::<serde_json::Value>(body)
                        .ok()
                        .is_some_and(|v| v.get("open_evidence").is_some());
                    (
                        format!("质检代理未给出明确的验收决定。{err}"),
                        super::decision_repair_prompt(
                            workspace,
                            &err.to_string(),
                            text_open_evidence,
                            preferred_language,
                        ),
                    )
                }
            };
            if continuations < max_continuations {
                continuations += 1;
                tracing::warn!(
                    attempt = continuations,
                    max_continuations,
                    reason = %error_message,
                    "quality gate agent did not return a clear decision; requesting continuation"
                );
                next_input = Message {
                    role: crate::llm::Role::User,
                    images: vec![],
                    content: prompt,
                };
                continue;
            }
            *session = None;
            return Err(RoleError {
                message: error_message,
                budget_blocked: false,
                usage: total_usage,
            });
        }
    };
    match frame {
        Some(frame) => FRAME.scope(frame, run_loop).await,
        None => run_loop.await,
    }
}

#[cfg(test)]
mod tests;
