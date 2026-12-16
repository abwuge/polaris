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

pub(super) async fn review(
    client: &dyn AgentClient,
    model: &ModelId,
    submission: Message,
    receipts: Receipts<'_>,
    frame: Option<Frame>,
    session: &mut Option<agent_evidence::Session>,
) -> RoleResult<ReviewDecision> {
    if frame.as_ref().is_some_and(|f| f.task_tokens_left.is_some()) {
        return Err(RoleError {
            message: "质检代理无法预留 token。请选择 API 连接或取消任务 token 上限。".into(),
            budget_blocked: true,
            usage: TokenUsage::default(),
        });
    }
    let workspace = frame.is_some();
    let originals = (workspace || !receipts.outputs.is_empty() || !receipts.checks.is_empty())
        .then_some(&receipts as &dyn agent_evidence::Evidence);
    let review = async {
        let active = if let Some(active) = session {
            active.follow_up(submission).await?;
            active
        } else {
            let assignment = AgentAssignment {
                model: model.clone(),
                instructions: concat!(
                    include_str!("../../../../prompts/qa.md"),
                    "\nFor open_evidence, copy the exact evidence_id value listed for this delivery in ",
                    "new_tool_output_excerpts or check_results. Never use event or message IDs, paths, or attachment hashes. ",
                    "If evidence_not_in_scope is returned, correct the lookup with a listed ID or use available evidence. ",
                    "Only a verdict or run_check may be returned as text."
                ).into(),
                goal: submission.content,
                images: submission.images,
                tools: vec![],
                session_key: None,
                resume: false,
            };
            // The first check can produce this review's first original.
            // Register the read-only tool up front. Each turn authorizes only
            // the receipts actually present in its current snapshot.
            session.insert(
                agent_evidence::Session::start(client, assignment, originals.is_some()).await?,
            )
        };
        active.receive(originals).await
    };
    let (text, usage) = match frame {
        Some(frame) => FRAME.scope(frame, review).await,
        None => review.await,
    }
    .map_err(|error| RoleError::from_model(error, TokenUsage::default()))?;
    let invalid = |message: String| RoleError {
        message,
        budget_blocked: false,
        usage,
    };
    let answer = serde_json::from_str::<Answer>(agent_evidence::json_body(&text))
        .map_err(|err| invalid(format!("质检代理未给出明确的验收决定。{err}")))?;
    let decision = match answer {
        Answer::Check { run_check } if workspace => ReviewDecision::Check { run_check },
        Answer::Check { .. } => return Err(invalid("本次质检没有可执行检查的工作区".into())),
        Answer::Verdict {
            passed,
            criteria,
            reason,
        } => {
            if reason.trim().is_empty() {
                return Err(invalid("质检代理未说明验收依据".into()));
            }
            ReviewDecision::Verdict(ParsedOutcome {
                criteria,
                passed,
                reason,
            })
        }
    };
    Ok((decision, usage))
}

#[cfg(test)]
mod tests;
